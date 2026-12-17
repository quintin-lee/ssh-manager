use crate::config::model::{ConfigFile, Node};
use crate::error::AppError;
use crate::ssh::jump::{connect_session_chain, ConnectedChain};
use crate::ssh::sftp::SftpClient;
use crate::ssh::{
    start_remote_forward, start_single_dynamic_forward_rw, start_single_local_forward_rw,
    stop_remote_forward, ConnectOptions, InteractionPrompt, RemoteTunnelHandle, TunnelHandle,
    TunnelRule,
};
use crate::t;
use crate::tui::input::TextInput;
use crate::tui::terminal::TermScreen;
use russh::client as russh_client;
use russh::client::Msg;
use russh::{Channel, ChannelMsg};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot, RwLock};

pub type SftpReqTx = mpsc::UnboundedSender<oneshot::Sender<Result<SftpClient, AppError>>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTunnelInfo {
    pub id: usize,
    pub rule: TunnelRule,
    pub listen_display: String,
    pub target_display: String,
}

pub enum TunnelReq {
    Start {
        rule: TunnelRule,
        reply: oneshot::Sender<Result<ActiveTunnelInfo, AppError>>,
    },
    Stop {
        id: usize,
        reply: oneshot::Sender<Result<(), AppError>>,
    },
    List {
        reply: oneshot::Sender<Vec<ActiveTunnelInfo>>,
    },
}

pub type TunnelReqTx = mpsc::UnboundedSender<TunnelReq>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabStatus {
    Connecting,
    Active,
    Exited(i32),
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitMode {
    Single,
    Horizontal,
    Vertical,
}

impl SplitMode {
    pub fn next(self) -> Self {
        match self {
            Self::Single => Self::Horizontal,
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Single,
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Single => t!("tui.layout_single"),
            Self::Horizontal => t!("tui.layout_horizontal"),
            Self::Vertical => t!("tui.layout_vertical"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitPane {
    Primary,
    Secondary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceFocus {
    Sidebar,
    Terminal,
    ComposeBar,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCmd {
    Data(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    Output { id: usize, bytes: Vec<u8> },
    Exited { id: usize, code: i32 },
    Error { id: usize, message: String },
}

pub struct SessionTab {
    pub id: usize,
    pub node: Node,
    pub screen: TermScreen,
    pub status: TabStatus,
    pub unread: bool,
    pub cmd_tx: mpsc::UnboundedSender<SessionCmd>,
    pub sftp_req_tx: Option<SftpReqTx>,
    pub tunnel_req_tx: Option<TunnelReqTx>,
    pub connecting_since: Option<std::time::Instant>,
    pub cancel_handle: Option<tokio::task::AbortHandle>,
    pub auto_reconnect: bool,
    pub reconnect_attempts: u32,
    pub next_reconnect_at: Option<std::time::Instant>,
    pub last_exit_reason: Option<String>,
    pub has_connected: bool,
}

fn env_auto_reconnect_default() -> bool {
    std::env::var("SSHM_AUTO_RECONNECT")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

pub struct SessionManager {
    next_id: usize,
    pub tabs: Vec<SessionTab>,
    pub active_tab: usize,
    pub secondary_tab: usize,
    pub split_mode: SplitMode,
    pub active_pane: SplitPane,
    pub show_inspector: bool,
    pub focus: WorkspaceFocus,
    pub compose_input: TextInput,
    event_tx: mpsc::UnboundedSender<SessionEvent>,
    event_rx: mpsc::UnboundedReceiver<SessionEvent>,
    pending_output_events: Arc<AtomicUsize>,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    pub fn new() -> Self {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        Self {
            next_id: 1,
            tabs: Vec::new(),
            active_tab: 0,
            secondary_tab: 0,
            split_mode: SplitMode::Single,
            active_pane: SplitPane::Primary,
            show_inspector: true,
            focus: WorkspaceFocus::Sidebar,
            compose_input: TextInput::default(),
            event_tx,
            event_rx,
            pending_output_events: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn pending_output_counter(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.pending_output_events)
    }

    pub fn has_tabs(&self) -> bool {
        !self.tabs.is_empty()
    }

    pub fn is_showing_terminal(&self) -> bool {
        !self.tabs.is_empty() && !self.show_inspector
    }

    pub fn event_sender(&self) -> mpsc::UnboundedSender<SessionEvent> {
        self.event_tx.clone()
    }

    pub fn allocate_id(&mut self) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn add_tab_with_id(
        &mut self,
        id: usize,
        node: Node,
        cols: u16,
        rows: u16,
        cmd_tx: mpsc::UnboundedSender<SessionCmd>,
    ) {
        let tab = SessionTab {
            id,
            node,
            screen: TermScreen::new(cols, rows),
            status: TabStatus::Active,
            unread: false,
            cmd_tx,
            sftp_req_tx: None,
            tunnel_req_tx: None,
            connecting_since: None,
            cancel_handle: None,
            auto_reconnect: env_auto_reconnect_default(),
            reconnect_attempts: 0,
            next_reconnect_at: None,
            last_exit_reason: None,
            has_connected: true,
        };
        self.tabs.push(tab);
        let new_idx = self.tabs.len() - 1;
        match (self.split_mode, self.active_pane) {
            (SplitMode::Single, _) | (_, SplitPane::Primary) => {
                self.active_tab = new_idx;
            }
            (_, SplitPane::Secondary) => {
                self.secondary_tab = new_idx;
            }
        }
        self.show_inspector = false;
        self.focus = WorkspaceFocus::Terminal;
    }

    pub fn add_tab(
        &mut self,
        node: Node,
        cols: u16,
        rows: u16,
        cmd_tx: mpsc::UnboundedSender<SessionCmd>,
    ) -> usize {
        let id = self.allocate_id();
        self.add_tab_with_id(id, node, cols, rows, cmd_tx);
        id
    }

    pub fn add_connecting_tab(
        &mut self,
        id: usize,
        node: Node,
        cols: u16,
        rows: u16,
        cancel_handle: tokio::task::AbortHandle,
    ) {
        let (dummy_tx, _dummy_rx) = mpsc::unbounded_channel();
        let tab = SessionTab {
            id,
            node,
            screen: TermScreen::new(cols, rows),
            status: TabStatus::Connecting,
            unread: false,
            cmd_tx: dummy_tx,
            sftp_req_tx: None,
            tunnel_req_tx: None,
            connecting_since: Some(std::time::Instant::now()),
            cancel_handle: Some(cancel_handle),
            auto_reconnect: env_auto_reconnect_default(),
            reconnect_attempts: 0,
            next_reconnect_at: None,
            last_exit_reason: None,
            has_connected: false,
        };
        self.tabs.push(tab);
        let new_idx = self.tabs.len() - 1;
        match (self.split_mode, self.active_pane) {
            (SplitMode::Single, _) | (_, SplitPane::Primary) => {
                self.active_tab = new_idx;
            }
            (_, SplitPane::Secondary) => {
                self.secondary_tab = new_idx;
            }
        }
        self.show_inspector = false;
        self.focus = WorkspaceFocus::Terminal;
    }

    pub fn attach_established_tab(
        &mut self,
        id: usize,
        cmd_tx: mpsc::UnboundedSender<SessionCmd>,
        sftp_req_tx: Option<SftpReqTx>,
        tunnel_req_tx: Option<TunnelReqTx>,
        size: (u16, u16),
    ) -> bool {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return false;
        };
        if !matches!(tab.status, TabStatus::Connecting) {
            return false;
        }
        tab.cmd_tx = cmd_tx;
        tab.sftp_req_tx = sftp_req_tx;
        tab.tunnel_req_tx = tunnel_req_tx;
        tab.status = TabStatus::Active;
        tab.connecting_since = None;
        tab.cancel_handle = None;
        tab.reconnect_attempts = 0;
        tab.next_reconnect_at = None;
        tab.last_exit_reason = None;
        if tab.has_connected {
            tab.screen
                .feed_bytes(format!("\r\n\x1b[32m{}\x1b[0m\r\n", t!("tui.reconnected")).as_bytes());
        }
        tab.has_connected = true;
        let cols = size.0.max(10);
        let rows = size.1.max(4);
        if tab.screen.size() != (cols, rows) {
            tab.screen.resize(cols, rows);
        }
        true
    }

    pub fn begin_reconnect_tab(
        &mut self,
        id: usize,
        cancel_handle: tokio::task::AbortHandle,
    ) -> bool {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return false;
        };
        if let Some(prev) = tab.cancel_handle.take() {
            prev.abort();
        }
        tab.sftp_req_tx = None;
        tab.tunnel_req_tx = None;
        tab.status = TabStatus::Connecting;
        tab.connecting_since = Some(std::time::Instant::now());
        tab.next_reconnect_at = None;
        tab.cancel_handle = Some(cancel_handle);
        tab.screen
            .feed_bytes(t!("tui.reconnecting_status").as_bytes());
        true
    }

    pub fn mark_tab_error(&mut self, id: usize, message: String) -> bool {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return false;
        };
        tab.last_exit_reason = Some(message.clone());
        tab.status = TabStatus::Error(message);
        tab.connecting_since = None;
        tab.cancel_handle = None;
        tab.sftp_req_tx = None;
        tab.tunnel_req_tx = None;
        if tab.auto_reconnect && tab.reconnect_attempts < 5 {
            let secs = 2u64.pow(tab.reconnect_attempts.min(4));
            tab.next_reconnect_at =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(secs));
        }
        true
    }

    pub fn cancel_reconnect_schedule(&mut self, id: usize) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            if let Some(prev) = tab.cancel_handle.take() {
                prev.abort();
            }
            tab.next_reconnect_at = None;
            tab.connecting_since = None;
            if matches!(tab.status, TabStatus::Connecting) {
                tab.status = TabStatus::Error(t!("tui.reconnect_cancelled"));
                tab.last_exit_reason = Some(t!("tui.reconnect_cancelled"));
            }
        }
    }

    pub fn due_reconnect_tabs(&mut self, now: std::time::Instant) -> Vec<(usize, Node)> {
        let mut due = Vec::new();
        for tab in &mut self.tabs {
            if !matches!(tab.status, TabStatus::Connecting | TabStatus::Active) {
                if let Some(at) = tab.next_reconnect_at {
                    if now >= at {
                        tab.next_reconnect_at = None;
                        tab.reconnect_attempts = tab.reconnect_attempts.saturating_add(1);
                        due.push((tab.id, tab.node.clone()));
                    }
                }
            }
        }
        due
    }

    pub fn toggle_focused_auto_reconnect(&mut self) -> Option<(String, bool)> {
        let tab = self.focused_tab_mut()?;
        tab.auto_reconnect = !tab.auto_reconnect;
        if !tab.auto_reconnect {
            tab.next_reconnect_at = None;
        }
        Some((tab.node.name.clone(), tab.auto_reconnect))
    }

    pub fn has_connecting_tabs(&self) -> bool {
        self.tabs
            .iter()
            .any(|t| matches!(t.status, TabStatus::Connecting))
    }

    pub fn tab_size_for_id(&self, id: usize) -> Option<(u16, u16)> {
        self.tabs
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.screen.size())
    }

    /// Find the first `Active` or `Connecting` tab matching `node`.
    pub fn find_active_tab_for_node(&self, node: &Node) -> Option<usize> {
        self.tabs.iter().position(|t| {
            matches!(t.status, TabStatus::Active | TabStatus::Connecting)
                && t.node.name == node.name
                && t.node.host == node.host
                && t.node.port == node.port
        })
    }

    /// Return `(node, sftp_req_tx)` for the focused active tab if it supports SFTP reuse.
    pub fn sftp_sender_for_focused(&self) -> Option<(Node, SftpReqTx)> {
        let tab = self.focused_tab()?;
        if !matches!(tab.status, TabStatus::Active) {
            return None;
        }
        tab.sftp_req_tx.clone().map(|tx| (tab.node.clone(), tx))
    }

    /// Return `sftp_req_tx` for an existing `Active` tab matching `node`.
    pub fn sftp_sender_for_node(&self, node: &Node) -> Option<SftpReqTx> {
        self.tabs
            .iter()
            .find(|t| {
                matches!(t.status, TabStatus::Active)
                    && t.node.name == node.name
                    && t.node.host == node.host
                    && t.node.port == node.port
                    && t.sftp_req_tx.is_some()
            })
            .and_then(|t| t.sftp_req_tx.clone())
    }

    pub fn focused_tab_index(&self) -> Option<usize> {
        if self.tabs.is_empty() {
            return None;
        }
        let idx = match (self.split_mode, self.active_pane) {
            (SplitMode::Single, _) | (_, SplitPane::Primary) => self.active_tab,
            (_, SplitPane::Secondary) => self.secondary_tab,
        };
        Some(idx.min(self.tabs.len() - 1))
    }

    pub fn focused_tab(&self) -> Option<&SessionTab> {
        self.focused_tab_index().and_then(|i| self.tabs.get(i))
    }

    pub fn focused_tab_mut(&mut self) -> Option<&mut SessionTab> {
        self.focused_tab_index().and_then(|i| self.tabs.get_mut(i))
    }

    fn visible_tab_indices(&self) -> (Option<usize>, Option<usize>) {
        if !self.is_showing_terminal() {
            return (None, None);
        }
        let primary = Some(self.active_tab.min(self.tabs.len() - 1));
        let secondary = if self.split_mode != SplitMode::Single && self.tabs.len() >= 2 {
            Some(self.secondary_tab.min(self.tabs.len() - 1))
        } else {
            None
        };
        (primary, secondary)
    }

    pub fn poll_events(&mut self) -> bool {
        let mut changed = false;
        let (vis_p, vis_s) = self.visible_tab_indices();
        while let Ok(ev) = self.event_rx.try_recv() {
            changed = true;
            match ev {
                SessionEvent::Output { id, bytes } => {
                    let _ = self.pending_output_events.try_update(
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                        |n| Some(n.saturating_sub(1)),
                    );
                    if let Some((idx, tab)) =
                        self.tabs.iter_mut().enumerate().find(|(_, t)| t.id == id)
                    {
                        tab.screen.feed_bytes(&bytes);
                        let is_visible = Some(idx) == vis_p || Some(idx) == vis_s;
                        if !is_visible {
                            tab.unread = true;
                        }
                    }
                }
                SessionEvent::Exited { id, code } => {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
                        tab.sftp_req_tx = None;
                        tab.tunnel_req_tx = None;
                        tab.connecting_since = None;
                        tab.cancel_handle = None;
                        tab.last_exit_reason = Some(t!("tui.exit_code", "code", code.to_string()));
                        tab.status = TabStatus::Exited(code);
                        if tab.auto_reconnect && code != 0 && tab.reconnect_attempts < 5 {
                            let secs = 2u64.pow(tab.reconnect_attempts.min(4));
                            tab.next_reconnect_at = Some(
                                std::time::Instant::now() + std::time::Duration::from_secs(secs),
                            );
                        }
                    }
                }
                SessionEvent::Error { id, message } => {
                    self.mark_tab_error(id, message);
                }
            }
        }
        changed
    }

    pub fn send_bytes_to_focused(&self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let Some(tab) = self.focused_tab() else {
            return false;
        };
        if tab.status != TabStatus::Active {
            return false;
        }
        tab.cmd_tx.send(SessionCmd::Data(bytes.to_vec())).is_ok()
    }

    pub fn broadcast_command(&mut self, cmd: &str) -> usize {
        let mut payload = cmd.as_bytes().to_vec();
        if !payload.ends_with(b"\r") && !payload.ends_with(b"\n") {
            payload.push(b'\r');
        }
        let mut sent = 0usize;
        for tab in &self.tabs {
            if tab.status == TabStatus::Active
                && tab.cmd_tx.send(SessionCmd::Data(payload.clone())).is_ok()
            {
                sent += 1;
            }
        }
        sent
    }

    pub fn select_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        self.show_inspector = false;
        match (self.split_mode, self.active_pane) {
            (SplitMode::Single, _) | (_, SplitPane::Primary) => {
                self.active_tab = idx;
            }
            (_, SplitPane::Secondary) => {
                self.secondary_tab = idx;
            }
        }
        self.tabs[idx].unread = false;
        self.focus = WorkspaceFocus::Terminal;
    }

    pub fn cycle_tab(&mut self, forward: bool) {
        if self.tabs.is_empty() {
            return;
        }
        let cur = self.focused_tab_index().unwrap_or(0);
        let next = if forward {
            (cur + 1) % self.tabs.len()
        } else if cur == 0 {
            self.tabs.len() - 1
        } else {
            cur - 1
        };
        self.select_tab(next);
    }

    pub fn cycle_split_mode(&mut self) -> Result<SplitMode, String> {
        if self.tabs.len() < 2 {
            self.split_mode = SplitMode::Single;
            self.active_pane = SplitPane::Primary;
            return Err(t!("tui.need_two_tabs"));
        }
        self.split_mode = self.split_mode.next();
        self.show_inspector = false;
        if self.split_mode == SplitMode::Single {
            self.active_pane = SplitPane::Primary;
        } else {
            if self.secondary_tab >= self.tabs.len() || self.secondary_tab == self.active_tab {
                self.secondary_tab = (self.active_tab + 1) % self.tabs.len();
            }
            if let Some(tab) = self.tabs.get_mut(self.secondary_tab) {
                tab.unread = false;
            }
        }
        Ok(self.split_mode)
    }

    pub fn toggle_split_pane_focus(&mut self) {
        if self.split_mode != SplitMode::Single && self.tabs.len() >= 2 {
            self.active_pane = match self.active_pane {
                SplitPane::Primary => SplitPane::Secondary,
                SplitPane::Secondary => SplitPane::Primary,
            };
            if let Some(tab) = self.focused_tab_mut() {
                tab.unread = false;
            }
        }
    }

    pub fn swap_split_panes(&mut self) -> Result<(), String> {
        if self.split_mode == SplitMode::Single || self.tabs.len() < 2 {
            return Err(t!("tui.not_in_split_mode"));
        }
        std::mem::swap(&mut self.active_tab, &mut self.secondary_tab);
        Ok(())
    }

    pub fn close_focused_tab(&mut self) -> Option<String> {
        let idx = self.focused_tab_index()?;
        self.close_tab_at(idx)
    }

    pub fn close_tab_at(&mut self, idx: usize) -> Option<String> {
        if idx >= self.tabs.len() {
            return None;
        }
        let mut removed = self.tabs.remove(idx);
        if let Some(cancel) = removed.cancel_handle.take() {
            cancel.abort();
        }
        let _ = removed.cmd_tx.send(SessionCmd::Close);

        if self.tabs.is_empty() {
            self.active_tab = 0;
            self.secondary_tab = 0;
            self.split_mode = SplitMode::Single;
            self.active_pane = SplitPane::Primary;
            self.show_inspector = true;
            self.focus = WorkspaceFocus::Sidebar;
        } else {
            if self.active_tab >= self.tabs.len() {
                self.active_tab = self.tabs.len() - 1;
            }
            if self.secondary_tab >= self.tabs.len() {
                self.secondary_tab = self.tabs.len() - 1;
            }
            if self.tabs.len() < 2 {
                self.split_mode = SplitMode::Single;
                self.active_pane = SplitPane::Primary;
            }
            if let Some(tab) = self.focused_tab_mut() {
                tab.unread = false;
            }
        }
        Some(removed.node.name)
    }

    pub fn resize_visible_tabs(
        &mut self,
        primary_size: (u16, u16),
        secondary_size: Option<(u16, u16)>,
    ) {
        if !self.is_showing_terminal() {
            return;
        }
        let primary_idx = self.active_tab.min(self.tabs.len() - 1);
        Self::resize_tab(&mut self.tabs[primary_idx], primary_size);

        if let Some(sec_size) = secondary_size {
            if self.split_mode != SplitMode::Single && self.tabs.len() >= 2 {
                let sec_idx = self.secondary_tab.min(self.tabs.len() - 1);
                if sec_idx != primary_idx {
                    Self::resize_tab(&mut self.tabs[sec_idx], sec_size);
                }
            }
        }
    }

    fn resize_tab(tab: &mut SessionTab, size: (u16, u16)) {
        let cols = size.0.max(10);
        let rows = size.1.max(4);
        if tab.screen.size() != (cols, rows) {
            tab.screen.resize(cols, rows);
            if tab.status == TabStatus::Active {
                let _ = tab.cmd_tx.send(SessionCmd::Resize { cols, rows });
            }
        }
    }
}

pub async fn open_ssh_channel_for_tab(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    cols: u16,
    rows: u16,
) -> Result<(ConnectedChain, Channel<Msg>), AppError> {
    let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    let opts = ConnectOptions::for_node(node);
    let russh_cfg = Arc::new(russh_client::Config {
        keepalive_interval: opts.keepalive_interval,
        keepalive_max: opts.keepalive_max,
        inactivity_timeout: None,
        ..Default::default()
    });

    let chain = connect_session_chain(
        cfg,
        node,
        known_hosts_path,
        &home,
        prompter,
        russh_cfg,
        opts.connect_timeout,
    )
    .await?;

    let channel = chain.target_handle.channel_open_session().await?;
    let term = std::env::var("TERM").unwrap_or_else(|_| "xterm-256color".to_string());
    channel
        .request_pty(false, &term, cols as u32, rows as u32, 0, 0, &[])
        .await?;
    channel.request_shell(true).await?;
    Ok((chain, channel))
}

pub fn spawn_tab_channel_task(
    rt: &Handle,
    tab_id: usize,
    chain: ConnectedChain,
    mut channel: Channel<Msg>,
    event_tx: mpsc::UnboundedSender<SessionEvent>,
    pending_output_events: Arc<AtomicUsize>,
) -> (mpsc::UnboundedSender<SessionCmd>, SftpReqTx, TunnelReqTx) {
    enum TunnelGuard {
        Local(TunnelHandle),
        Remote(RemoteTunnelHandle),
    }
    struct ActiveTunnel {
        id: usize,
        rule: TunnelRule,
        listen_display: String,
        target_display: String,
        guard: TunnelGuard,
    }

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<SessionCmd>();
    let (sftp_tx, mut sftp_rx) =
        mpsc::unbounded_channel::<oneshot::Sender<Result<SftpClient, AppError>>>();
    let (tunnel_tx, mut tunnel_rx) = mpsc::unbounded_channel::<TunnelReq>();
    type StartResult = (
        TunnelRule,
        oneshot::Sender<Result<ActiveTunnelInfo, AppError>>,
        Result<(String, String, TunnelGuard), AppError>,
    );
    let (start_done_tx, mut start_done_rx) = mpsc::unbounded_channel::<StartResult>();

    let handle_rw = Arc::new(RwLock::new(chain.target_handle));
    let remote_registry = chain.remote_forwards;
    let _bastions = chain._bastion_handles;

    rt.spawn(async move {
        const MAX_PENDING_OUTPUT_EVENTS: usize = 4096;
        let send_output = |data: &[u8]| {
            let current = pending_output_events.load(Ordering::Relaxed);
            if current >= MAX_PENDING_OUTPUT_EVENTS {
                return;
            }
            pending_output_events.fetch_add(1, Ordering::Relaxed);
            if event_tx
                .send(SessionEvent::Output {
                    id: tab_id,
                    bytes: data.to_vec(),
                })
                .is_err()
            {
                let _ = pending_output_events.try_update(
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                    |n| Some(n.saturating_sub(1)),
                );
            }
        };
        let mut exit_code: i32 = 0;
        let mut active_tunnels: Vec<ActiveTunnel> = Vec::new();
        let mut next_tunnel_id: usize = 1;

        loop {
            tokio::select! {
                Some(reply) = sftp_rx.recv() => {
                    let handle = Arc::clone(&handle_rw);
                    tokio::spawn(async move {
                        let guard = handle.read().await;
                        let res = match tokio::time::timeout(
                            Duration::from_secs(15),
                            SftpClient::from_handle(&guard),
                        )
                        .await
                        {
                            Ok(res) => res,
                            Err(_) => Err(AppError::Message(
                                t!("tui.sftp_channel_interrupted").to_string(),
                            )),
                        };
                        let _ = reply.send(res);
                    });
                }
                Some(req) = tunnel_rx.recv() => {
                    match req {
                        TunnelReq::Start { rule, reply } => {
                            let handle = Arc::clone(&handle_rw);
                            let registry = Arc::clone(&remote_registry);
                            let rule_c = rule.clone();
                            let done_tx = start_done_tx.clone();
                            tokio::spawn(async move {
                                let res = match &rule_c {
                                    TunnelRule::Local(spec) => {
                                        start_single_local_forward_rw(Arc::clone(&handle), spec)
                                            .await
                                            .map(|th| {
                                                let listen = th.local_addr.to_string();
                                                let (_, _, target) = rule_c.describe();
                                                (listen, target, TunnelGuard::Local(th))
                                            })
                                    }
                                    TunnelRule::Dynamic(spec) => {
                                        start_single_dynamic_forward_rw(Arc::clone(&handle), spec)
                                            .await
                                            .map(|th| {
                                                let listen = th.local_addr.to_string();
                                                let (_, _, target) = rule_c.describe();
                                                (listen, target, TunnelGuard::Local(th))
                                            })
                                    }
                                    TunnelRule::Remote(spec) => {
                                        let mut guard = handle.write().await;
                                        match tokio::time::timeout(
                                            Duration::from_secs(15),
                                            start_remote_forward(&mut guard, &registry, spec),
                                        )
                                        .await
                                        {
                                            Ok(res) => res.map(|rg| {
                                                let listen = format!(
                                                    "{}:{}",
                                                    rg.bind_addr, rg.bound_port
                                                );
                                                let (_, _, target) = rule_c.describe();
                                                (listen, target, TunnelGuard::Remote(rg))
                                            }),
                                            Err(_) => Err(AppError::Message(
                                                t!("tui.tunnel_op_timeout").to_string(),
                                            )),
                                        }
                                    }
                                };
                                let _ = done_tx.send((rule_c, reply, res));
                            });
                        }
                        TunnelReq::Stop { id, reply } => {
                            if let Some(pos) = active_tunnels.iter().position(|t| t.id == id) {
                                let removed = active_tunnels.remove(pos);
                                match removed.guard {
                                    TunnelGuard::Local(th) => {
                                        drop(th);
                                        let _ = reply.send(Ok(()));
                                    }
                                    TunnelGuard::Remote(rg) => {
                                        let handle = Arc::clone(&handle_rw);
                                        let registry = Arc::clone(&remote_registry);
                                        tokio::spawn(async move {
                                            let guard = handle.read().await;
                                            stop_remote_forward(
                                                &guard,
                                                &registry,
                                                &rg.bind_addr,
                                                rg.bound_port,
                                            )
                                            .await;
                                            let _ = reply.send(Ok(()));
                                        });
                                    }
                                }
                            } else {
                                let _ = reply.send(Err(AppError::Message(t!("tui.tunnel_not_found", "id", id.to_string()))));
                            }
                        }
                        TunnelReq::List { reply } => {
                            let list = active_tunnels
                                .iter()
                                .map(|t| ActiveTunnelInfo {
                                    id: t.id,
                                    rule: t.rule.clone(),
                                    listen_display: t.listen_display.clone(),
                                    target_display: t.target_display.clone(),
                                })
                                .collect();
                            let _ = reply.send(list);
                        }
                    }
                }
                Some((rule, reply, res)) = start_done_rx.recv() => {
                    match res {
                        Ok((listen_display, target_display, guard)) => {
                            let id = next_tunnel_id;
                            next_tunnel_id += 1;
                            let info = ActiveTunnelInfo {
                                id,
                                rule: rule.clone(),
                                listen_display: listen_display.clone(),
                                target_display: target_display.clone(),
                            };
                            active_tunnels.push(ActiveTunnel {
                                id,
                                rule,
                                listen_display,
                                target_display,
                                guard,
                            });
                            let _ = reply.send(Ok(info));
                        }
                        Err(e) => {
                            let _ = reply.send(Err(e));
                        }
                    }
                }
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(SessionCmd::Data(bytes)) => {
                            if channel.data(&bytes[..]).await.is_err() {
                                break;
                            }
                        }
                        Some(SessionCmd::Resize { cols, rows }) => {
                            let _ = channel.window_change(cols as u32, rows as u32, 0, 0).await;
                        }
                        Some(SessionCmd::Close) | None => {
                            let _ = channel.close().await;
                            break;
                        }
                    }
                }
                msg = channel.wait() => {
                    match msg {
                        Some(ChannelMsg::Data { data }) => {
                            send_output(&data);
                        }
                        Some(ChannelMsg::ExtendedData { data, .. }) => {
                            send_output(&data);
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => {
                            exit_code = exit_status as i32;
                        }
                        Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => {
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }

        let guard = handle_rw.read().await;
        for t in active_tunnels {
            match t.guard {
                TunnelGuard::Local(th) => drop(th),
                TunnelGuard::Remote(rg) => {
                    stop_remote_forward(&guard, &remote_registry, &rg.bind_addr, rg.bound_port)
                        .await;
                }
            }
        }
        let _ = guard
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await;
        let _ = event_tx.send(SessionEvent::Exited {
            id: tab_id,
            code: exit_code,
        });
    });

    (cmd_tx, sftp_tx, tunnel_tx)
}
