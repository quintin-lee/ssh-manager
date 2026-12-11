pub mod dir;
pub mod model;
pub mod ui;
pub mod ui_helpers;
pub mod worker;

pub use dir::{
    filtered_items, read_local_dir, record_dir_history, resolve_local_goto_path,
    resolve_remote_goto_path,
};
pub use model::{
    FileItem, PendingRemoteEdit, SftpModalState, SftpPane, SftpPromptMode, SftpPromptState,
    SftpWorkerCmd, SftpWorkerEvent, TransferDirection, TransferJob, TransferJobStatus,
};
pub use ui::{compute_sftp_layout, handle_sftp_key, handle_sftp_mouse, render_sftp_modal};
pub use ui_helpers::complete_goto_path;
pub use worker::{spawn_sftp_worker_connect, spawn_sftp_worker_from_tab};

pub fn format_eta_secs(secs: u64) -> String {
    if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        format!("{h}h{m:02}m")
    } else {
        let m = secs / 60;
        let s = secs % 60;
        format!("{m:02}:{s:02}")
    }
}
