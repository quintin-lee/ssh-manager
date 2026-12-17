use crate::config::model::{ConfigFile, EffectiveProbe, Node, ProbeMode};
use crate::ssh::jump::resolve_jump_chain;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, Semaphore};

const PROBE_TTL: Duration = Duration::from_secs(30);
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const PROBE_MAX_CONCURRENCY: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeStatus {
    Checking,
    Up,
    Down,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeTarget {
    pub key: (String, u16),
    pub enabled: bool,
}

pub fn resolve_probe_target(cfg: &ConfigFile, node: &Node) -> ProbeTarget {
    match ProbeMode::effective_for(node.probe, node.jump.is_some()) {
        EffectiveProbe::Disabled => ProbeTarget {
            key: (node.host.clone(), node.port),
            enabled: false,
        },
        EffectiveProbe::TcpFirstJump => {
            if let Ok(hops) = resolve_jump_chain(cfg, node) {
                if let Some(first) = hops.first() {
                    return ProbeTarget {
                        key: (first.host.clone(), first.port),
                        enabled: true,
                    };
                }
            }
            // Jump chain could not be resolved; probe the target directly
            // instead of silently showing a neutral/disabled status.
            ProbeTarget {
                key: (node.host.clone(), node.port),
                enabled: true,
            }
        }
        EffectiveProbe::TcpTarget => ProbeTarget {
            key: (node.host.clone(), node.port),
            enabled: true,
        },
    }
}

pub struct ProbeManager {
    rt: Handle,
    semaphore: Arc<Semaphore>,
    cache: HashMap<(String, u16), (ProbeStatus, Option<u32>, Instant)>,
    tx: mpsc::UnboundedSender<((String, u16), ProbeStatus, Option<u32>)>,
    rx: mpsc::UnboundedReceiver<((String, u16), ProbeStatus, Option<u32>)>,
}

impl ProbeManager {
    pub fn new(rt: Handle) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            rt,
            semaphore: Arc::new(Semaphore::new(PROBE_MAX_CONCURRENCY)),
            cache: HashMap::new(),
            tx,
            rx,
        }
    }

    pub fn schedule_missing(&mut self, targets: Vec<ProbeTarget>) {
        let now = Instant::now();
        let mut seen = HashSet::new();
        for target in targets {
            if !target.enabled {
                self.cache
                    .insert(target.key, (ProbeStatus::Disabled, None, now));
                continue;
            }
            if !seen.insert(target.key.clone()) {
                continue;
            }
            if let Some((status, _, checked_at)) = self.cache.get(&target.key) {
                if *status == ProbeStatus::Checking || now.duration_since(*checked_at) < PROBE_TTL {
                    continue;
                }
            }

            self.cache
                .insert(target.key.clone(), (ProbeStatus::Checking, None, now));
            let sem = Arc::clone(&self.semaphore);
            let tx = self.tx.clone();
            let key = target.key;
            self.rt.spawn(async move {
                let _permit = sem.acquire_owned().await;
                let started = Instant::now();
                let (status, latency_ms) = match tokio::time::timeout(
                    PROBE_TIMEOUT,
                    TcpStream::connect((key.0.as_str(), key.1)),
                )
                .await
                {
                    Ok(Ok(_stream)) => {
                        let ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
                        (ProbeStatus::Up, Some(ms))
                    }
                    _ => (ProbeStatus::Down, None),
                };
                let _ = tx.send((key, status, latency_ms));
            });
        }
    }

    pub fn status_of(&self, key: &(String, u16)) -> ProbeStatus {
        self.cache
            .get(key)
            .map(|(s, _, _)| *s)
            .unwrap_or(ProbeStatus::Checking)
    }

    /// Return the last measured TCP handshake latency in milliseconds for an `Up` target.
    pub fn latency_ms_of(&self, key: &(String, u16)) -> Option<u32> {
        self.cache.get(key).and_then(
            |(s, rtt, _)| {
                if *s == ProbeStatus::Up {
                    *rtt
                } else {
                    None
                }
            },
        )
    }

    pub fn poll_updates(&mut self) -> bool {
        let mut changed = false;
        let now = Instant::now();
        while let Ok((key, status, rtt)) = self.rx.try_recv() {
            self.cache.insert(key, (status, rtt, now));
            changed = true;
        }
        changed
    }

    pub fn invalidate(&mut self, key: &(String, u16)) {
        self.cache.remove(key);
    }

    pub fn clear(&mut self) {
        self.cache.clear();
    }

    pub fn has_pending(&self) -> bool {
        self.cache
            .values()
            .any(|(status, _, _)| *status == ProbeStatus::Checking)
    }
}
