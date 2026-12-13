use crate::config::model::{AuthType, Node, ProbeMode};
use crate::error::AppError;
use crate::t;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormField {
    Name,
    Group,
    Host,
    Port,
    User,
    AuthType,
    Pass,
    Keypath,
    Tags,
    Jump,
    Probe,
}

impl FormField {
    pub const ALL: [FormField; 11] = [
        Self::Name,
        Self::Group,
        Self::Host,
        Self::Port,
        Self::User,
        Self::AuthType,
        Self::Pass,
        Self::Keypath,
        Self::Tags,
        Self::Jump,
        Self::Probe,
    ];

    pub fn label(self) -> String {
        match self {
            Self::Name => t!("tui.field_name"),
            Self::Group => t!("tui.field_group"),
            Self::Host => t!("tui.field_host"),
            Self::Port => t!("tui.field_port"),
            Self::User => "User".to_string(),
            Self::AuthType => t!("tui.field_auth"),
            Self::Pass => t!("tui.field_pass"),
            Self::Keypath => t!("tui.field_keypath"),
            Self::Tags => t!("tui.field_tags"),
            Self::Jump => t!("tui.field_jump"),
            Self::Probe => t!("tui.field_probe"),
        }
    }

    pub fn is_choice(self) -> bool {
        matches!(self, Self::AuthType | Self::Probe)
    }
}

#[derive(Debug, Clone)]
pub struct NodeFormState {
    pub edit_id: Option<usize>,
    pub focused: usize,
    pub editing: bool,
    pub cursor: usize,
    pub reveal_pass: bool,
    pub values: [String; 11],
    pub preserved_keepalive_secs: Option<u64>,
    pub preserved_forwards: Vec<String>,
    pub error: Option<String>,
}

impl NodeFormState {
    pub fn new_add() -> Self {
        Self {
            edit_id: None,
            focused: 0,
            editing: false,
            cursor: 0,
            reveal_pass: false,
            values: [
                String::new(),
                "Default".to_string(),
                String::new(),
                "22".to_string(),
                "root".to_string(),
                "pass".to_string(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            ],
            preserved_keepalive_secs: None,
            preserved_forwards: Vec::new(),
            error: None,
        }
    }

    pub fn from_node(one_based_id: usize, node: &Node) -> Self {
        Self {
            edit_id: Some(one_based_id),
            focused: 0,
            editing: false,
            cursor: 0,
            reveal_pass: false,
            values: [
                node.name.clone(),
                node.group.clone(),
                node.host.clone(),
                node.port.to_string(),
                node.user.clone(),
                node.auth_type.as_str().to_string(),
                node.pass.clone(),
                node.keypath.clone(),
                node.tags.clone(),
                node.jump.clone().unwrap_or_default(),
                node.probe
                    .map(|p| p.as_str().to_string())
                    .unwrap_or_default(),
            ],
            preserved_keepalive_secs: node.keepalive_secs,
            preserved_forwards: node.forwards.clone(),
            error: None,
        }
    }

    pub fn new_clone(node: &Node) -> Self {
        let mut cloned = Self::from_node(0, node);
        cloned.edit_id = None;
        cloned.values[Self::field_index(FormField::Name)] = format!("{}-copy", node.name);
        cloned
    }

    pub fn begin_edit(&mut self) {
        self.editing = true;
        self.cursor = self.values[self.focused].len();
    }

    pub fn cycle_active_choice(&mut self, forward: bool) -> bool {
        match self.active_field() {
            FormField::AuthType => {
                let next = if self.values[self.focused].trim().eq_ignore_ascii_case("key") {
                    "pass"
                } else {
                    "key"
                };
                self.values[self.focused] = next.to_string();
                true
            }
            FormField::Probe => {
                let cur = self.values[self.focused].trim().to_ascii_lowercase();
                let next = match (cur.as_str(), forward) {
                    ("", true) => "tcp",
                    ("tcp", true) | ("icmp", true) => "none",
                    ("none", true) => "",
                    ("", false) => "none",
                    ("none", false) => "tcp",
                    ("tcp", false) | ("icmp", false) => "",
                    (_, true) => "tcp",
                    (_, false) => "",
                };
                self.values[self.focused] = next.to_string();
                true
            }
            _ => false,
        }
    }

    /// Cycle the currently focused field across candidate values (`[""] + candidates`).
    pub fn cycle_field_candidate(&mut self, candidates: &[String], forward: bool) -> bool {
        if candidates.is_empty() {
            return false;
        }
        let mut opts = Vec::with_capacity(candidates.len() + 1);
        if !candidates.iter().any(|c| c.is_empty()) {
            opts.push(String::new());
        }
        for c in candidates {
            if !opts.iter().any(|existing| existing == c) {
                opts.push(c.clone());
            }
        }
        let cur = self.values[self.focused].trim();
        let pos = opts.iter().position(|c| c == cur);
        let next_idx = match (pos, forward) {
            (Some(i), true) => (i + 1) % opts.len(),
            (Some(0), false) => opts.len() - 1,
            (Some(i), false) => i - 1,
            (None, true) => {
                if opts.len() > 1 && opts[0].is_empty() {
                    1
                } else {
                    0
                }
            }
            (None, false) => opts.len() - 1,
        };
        self.values[self.focused] = opts[next_idx].clone();
        self.cursor = self.values[self.focused].len();
        true
    }

    pub fn field_index(field: FormField) -> usize {
        FormField::ALL.iter().position(|&f| f == field).unwrap_or(0)
    }

    pub fn get_field(&self, field: FormField) -> &str {
        &self.values[Self::field_index(field)]
    }

    pub fn set_field(&mut self, field: FormField, value: &str) {
        self.values[Self::field_index(field)] = value.to_string();
    }

    pub fn active_field(&self) -> FormField {
        FormField::ALL[self.focused]
    }

    pub fn to_node(&self) -> Result<Node, AppError> {
        let name = self.get_field(FormField::Name).trim();
        let host = self.get_field(FormField::Host).trim();
        if name.is_empty() {
            return Err(AppError::ConfigValidation(t!("tui.name_empty").to_string()));
        }
        if host.is_empty() {
            return Err(AppError::ConfigValidation(t!("tui.host_empty").to_string()));
        }

        let port_raw = self.get_field(FormField::Port).trim();
        let port: u16 = if port_raw.is_empty() {
            22
        } else {
            port_raw.parse::<u16>().map_err(|_| {
                AppError::ConfigValidation(t!("tui.invalid_port", "port_raw", port_raw))
            })?
        };
        if port == 0 {
            return Err(AppError::ConfigValidation(t!("tui.port_range").to_string()));
        }

        let group = self.get_field(FormField::Group).trim();
        let group = if group.is_empty() { "Default" } else { group }.to_string();
        let user = self.get_field(FormField::User).trim();
        let user = if user.is_empty() { "root" } else { user }.to_string();

        let auth_raw = self
            .get_field(FormField::AuthType)
            .trim()
            .to_ascii_lowercase();
        let auth_type = match auth_raw.as_str() {
            "" | "pass" => AuthType::Pass,
            "key" => AuthType::Key,
            other => {
                return Err(AppError::ConfigValidation(t!(
                    "tui.auth_type_invalid",
                    "other",
                    other
                )))
            }
        };

        let jump = {
            let j = self.get_field(FormField::Jump).trim();
            if j.is_empty() {
                None
            } else {
                Some(j.to_string())
            }
        };

        let probe_raw = self.get_field(FormField::Probe).trim().to_ascii_lowercase();
        let probe = match probe_raw.as_str() {
            "" => None,
            "tcp" => Some(ProbeMode::Tcp),
            "icmp" => Some(ProbeMode::Icmp),
            "none" => Some(ProbeMode::None),
            other => {
                return Err(AppError::ConfigValidation(t!(
                    "tui.probe_mode_invalid",
                    "other",
                    other
                )))
            }
        };

        Ok(Node {
            name: name.to_string(),
            group,
            host: host.to_string(),
            port,
            user,
            auth_type,
            pass: self.get_field(FormField::Pass).to_string(),
            keypath: self.get_field(FormField::Keypath).trim().to_string(),
            tags: self.get_field(FormField::Tags).trim().to_string(),
            jump,
            probe,
            keepalive_secs: self.preserved_keepalive_secs,
            forwards: self.preserved_forwards.clone(),
        })
    }
}
