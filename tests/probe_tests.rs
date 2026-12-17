use ssh_manager::config::model::{AuthType, ConfigFile, Node, ProbeMode};
use ssh_manager::probe::{resolve_probe_target, ProbeManager, ProbeStatus, ProbeTarget};
use std::time::Duration;
use tokio::net::TcpListener;

fn mk_node(
    name: &str,
    host: &str,
    port: u16,
    jump: Option<&str>,
    probe: Option<ProbeMode>,
) -> Node {
    Node {
        name: name.to_string(),
        group: "Default".to_string(),
        host: host.to_string(),
        port,
        user: "root".to_string(),
        auth_type: AuthType::Pass,
        pass: String::new(),
        keypath: String::new(),
        tags: String::new(),
        jump: jump.map(str::to_string),
        probe,
        keepalive_secs: None,
        forwards: Vec::new(),
    }
}

#[tokio::test]
async fn test_probe_up_and_down_against_ephemeral_listener() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = listener.local_addr().unwrap();

    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let down_addr = dead.local_addr().unwrap();
    drop(dead);

    let mut mgr = ProbeManager::new(tokio::runtime::Handle::current());
    let up_key = (up_addr.ip().to_string(), up_addr.port());
    let down_key = (down_addr.ip().to_string(), down_addr.port());

    mgr.schedule_missing(vec![
        ProbeTarget {
            key: up_key.clone(),
            enabled: true,
        },
        ProbeTarget {
            key: down_key.clone(),
            enabled: true,
        },
    ]);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        mgr.poll_updates();
        if mgr.status_of(&up_key) != ProbeStatus::Checking
            && mgr.status_of(&down_key) != ProbeStatus::Checking
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(mgr.status_of(&up_key), ProbeStatus::Up);
    assert_eq!(mgr.status_of(&down_key), ProbeStatus::Down);
}

#[test]
fn test_jump_node_defaults_to_probing_first_hop_and_respects_none() {
    let bastion = mk_node("bastion", "10.0.1.1", 2222, None, None);
    let app_default = mk_node("app", "192.168.99.5", 22, Some("bastion"), None);
    let app_none = mk_node(
        "app-none",
        "192.168.99.6",
        22,
        Some("bastion"),
        Some(ProbeMode::None),
    );
    let app_icmp = mk_node("app-icmp", "192.168.99.7", 22, None, Some(ProbeMode::Icmp));
    let app_explicit_tcp = mk_node(
        "app-tcp",
        "192.168.99.8",
        22,
        Some("bastion"),
        Some(ProbeMode::Tcp),
    );

    let cfg = ConfigFile {
        lang: None,
        nodes: vec![
            bastion,
            app_default.clone(),
            app_none.clone(),
            app_icmp.clone(),
            app_explicit_tcp.clone(),
        ],
    };

    assert_eq!(
        resolve_probe_target(&cfg, &app_default),
        ProbeTarget {
            key: ("10.0.1.1".to_string(), 2222),
            enabled: true,
        }
    );
    assert_eq!(
        resolve_probe_target(&cfg, &app_none),
        ProbeTarget {
            key: ("192.168.99.6".to_string(), 22),
            enabled: false,
        }
    );
    assert_eq!(
        resolve_probe_target(&cfg, &app_icmp),
        ProbeTarget {
            key: ("192.168.99.7".to_string(), 22),
            enabled: true,
        }
    );
    assert_eq!(
        resolve_probe_target(&cfg, &app_explicit_tcp),
        ProbeTarget {
            key: ("192.168.99.8".to_string(), 22),
            enabled: true,
        }
    );
}

#[test]
fn test_jump_resolution_failure_falls_back_to_target_probe() {
    let app = mk_node(
        "app-missing-jump",
        "192.168.99.9",
        2222,
        Some("missing-bastion"),
        None,
    );
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![app.clone()],
    };
    assert_eq!(
        resolve_probe_target(&cfg, &app),
        ProbeTarget {
            key: ("192.168.99.9".to_string(), 2222),
            enabled: true,
        }
    );
}

#[tokio::test]
async fn test_ttl_cache_prevents_rescan_within_30s() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let key = (addr.ip().to_string(), addr.port());

    let mut mgr = ProbeManager::new(tokio::runtime::Handle::current());
    mgr.schedule_missing(vec![ProbeTarget {
        key: key.clone(),
        enabled: true,
    }]);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        mgr.poll_updates();
        if mgr.status_of(&key) == ProbeStatus::Up {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(mgr.status_of(&key), ProbeStatus::Up);
    assert!(mgr.latency_ms_of(&key).is_some());

    // Drop listener; within 30s TTL cache should retain Up and not flip to Checking/Down
    drop(listener);
    mgr.schedule_missing(vec![ProbeTarget {
        key: key.clone(),
        enabled: true,
    }]);
    assert_eq!(mgr.status_of(&key), ProbeStatus::Up);

    mgr.invalidate(&key);
    mgr.schedule_missing(vec![ProbeTarget {
        key: key.clone(),
        enabled: true,
    }]);
    assert_eq!(mgr.status_of(&key), ProbeStatus::Checking);
    assert_eq!(mgr.latency_ms_of(&key), None);
}

#[tokio::test]
async fn test_probe_ipv6_loopback_target() {
    let Ok(listener) = TcpListener::bind("[::1]:0").await else {
        return; // Skip only if kernel has IPv6 disabled
    };
    let addr = listener.local_addr().unwrap();
    let key = ("::1".to_string(), addr.port());

    let mut mgr = ProbeManager::new(tokio::runtime::Handle::current());
    mgr.schedule_missing(vec![ProbeTarget {
        key: key.clone(),
        enabled: true,
    }]);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        mgr.poll_updates();
        if mgr.status_of(&key) != ProbeStatus::Checking {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(mgr.status_of(&key), ProbeStatus::Up);
}
