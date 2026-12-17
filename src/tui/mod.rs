pub mod app_loop;
pub mod app_state;
pub mod app_ui;
pub mod connect;
pub mod events;
pub mod filter;
pub mod form;
pub mod input;
pub mod render;
pub mod session;
pub mod sftp;
pub mod terminal;
pub mod theme;
pub mod tree;
pub mod ui_helpers;
pub mod workspace;

/// Re-exported by submodules for direct use by TUI main loop and external callers (maintains compatibility with original flat `mod.rs` public API).
pub use crate::tui::app_loop::run_tui;
pub use crate::tui::app_state::sanitize_base64_paste;
pub use crate::tui::app_state::{
    handle_list_key_event, list_view_plain_shortcut, ActiveAuthPrompt, AuthPromptReply,
    AuthPromptRequest, ConnectingInfo, ListCommand, ListPlainShortcut, ListUiState, MouseAction,
    MouseInteractionState, StatusToast, TuiMutationState, TuiPrompter,
};
pub use crate::tui::app_ui::{
    collect_form_candidates, handle_command_palette_key, handle_export_io_key,
    handle_form_input_key, handle_import_io_key, handle_snippets_key,
    handle_terminal_copy_or_scroll_key, load_snippets_for_config, open_export_prompt,
    open_import_prompt, TerminalCopyAction,
};
pub use crate::tui::connect::{handle_tunnels_key, open_tunnels_modal};
pub use crate::tui::events::{
    current_unix_ts, handle_auth_prompt_key, handle_workspace_mouse_event, resolve_history_node,
    AuthPromptOutcome,
};
pub use crate::tui::ui_helpers::{
    load_sidebar_width_pct, save_sidebar_width_pct, save_terminal_log_in_dir,
    write_suspend_sequence,
};
pub use crate::tui::workspace::{
    handle_workspace_global_key, workspace_resize_sidebar, workspace_swap_panes,
    workspace_toggle_compose, workspace_toggle_mouse, workspace_toggle_sidebar,
    workspace_toggle_split,
};
