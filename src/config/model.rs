use crate::error::AppError;
use crate::t;
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AuthType {
    #[default]
    Pass,
    Key,
}

impl AuthType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Key => "key",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeMode {
    Tcp,
    Icmp,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveProbe {
    TcpTarget,
    TcpFirstJump,
    Disabled,
}

impl ProbeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Icmp => "icmp",
            Self::None => "none",
        }
    }

    pub fn effective_for(probe: Option<ProbeMode>, has_jump: bool) -> EffectiveProbe {
        match probe {
            Some(ProbeMode::None) => EffectiveProbe::Disabled,
            // `probe: icmp` is a historical compatibility alias; probing
            // always uses a TCP connect to avoid external/raw-socket deps.
            Some(ProbeMode::Tcp) | Some(ProbeMode::Icmp) => EffectiveProbe::TcpTarget,
            None => {
                if has_jump {
                    EffectiveProbe::TcpFirstJump
                } else {
                    EffectiveProbe::TcpTarget
                }
            }
        }
    }
}

fn default_group() -> String {
    "Default".to_string()
}

fn default_port() -> u16 {
    22
}

fn default_user() -> String {
    "root".to_string()
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    let opt = Option::<T>::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

fn deserialize_group<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    Ok(match opt {
        Some(s) if !s.trim().is_empty() => s,
        _ => default_group(),
    })
}

fn deserialize_user<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    Ok(match opt {
        Some(s) if !s.trim().is_empty() => s,
        _ => default_user(),
    })
}

fn deserialize_port<'de, D>(deserializer: D) -> Result<u16, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum PortVal {
        Int(u64),
        Str(String),
    }

    let opt = Option::<PortVal>::deserialize(deserializer)?;
    match opt {
        None => Ok(default_port()),
        Some(PortVal::Int(v)) => u16::try_from(v).map_err(|_| {
            serde::de::Error::custom(t!("config.port_out_of_range", "v", v.to_string()))
        }),
        Some(PortVal::Str(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(default_port())
            } else {
                trimmed.parse::<u16>().map_err(|_| {
                    serde::de::Error::custom(t!("config.invalid_port", "trimmed", trimmed))
                })
            }
        }
    }
}

fn deserialize_optional_nonempty<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    Ok(opt.and_then(|s| {
        let t = s.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    }))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub name: String,
    #[serde(default = "default_group", deserialize_with = "deserialize_group")]
    pub group: String,
    pub host: String,
    #[serde(default = "default_port", deserialize_with = "deserialize_port")]
    pub port: u16,
    #[serde(default = "default_user", deserialize_with = "deserialize_user")]
    pub user: String,
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub auth_type: AuthType,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub pass: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub keypath: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub tags: String,
    #[serde(default, deserialize_with = "deserialize_optional_nonempty")]
    pub jump: Option<String>,
    #[serde(default)]
    pub probe: Option<ProbeMode>,
    #[serde(default, alias = "keepalive")]
    pub keepalive_secs: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub forwards: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigFile {
    /// 界面语言（如 en-US / zh-CN），未设置时使用默认 en-US
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub nodes: Vec<Node>,
}

pub fn parse_config_str(yaml: &str) -> Result<ConfigFile, AppError> {
    if yaml.trim().is_empty() {
        return Ok(ConfigFile::default());
    }
    let val: serde_yaml::Value = serde_yaml::from_str(yaml)?;
    if val.is_null() {
        return Ok(ConfigFile::default());
    }
    let cfg: ConfigFile = serde_yaml::from_value(val)?;
    Ok(cfg)
}

pub fn validate_config_str(yaml: &str) -> Result<ConfigFile, AppError> {
    if yaml.trim().is_empty() {
        return Err(AppError::MissingNodesHeader);
    }
    let val: serde_yaml::Value = serde_yaml::from_str(yaml)?;
    let has_nodes = match &val {
        serde_yaml::Value::Mapping(map) => map
            .keys()
            .any(|k| matches!(k, serde_yaml::Value::String(s) if s == "nodes")),
        _ => false,
    };
    if !has_nodes {
        return Err(AppError::MissingNodesHeader);
    }
    let cfg: ConfigFile = serde_yaml::from_value(val)?;
    validate_config(&cfg)?;
    Ok(cfg)
}

pub fn validate_config(cfg: &ConfigFile) -> Result<(), AppError> {
    for (idx, node) in cfg.nodes.iter().enumerate() {
        let pos = idx + 1;
        if node.name.trim().is_empty() {
            return Err(AppError::ConfigValidation(
                t!(
                    "err.config_validation.node_missing_name",
                    "pos",
                    &pos.to_string()
                )
                .to_string(),
            ));
        }
        if node.host.trim().is_empty() {
            return Err(AppError::ConfigValidation(
                t!(
                    "err.config_validation.node_missing_host",
                    "name",
                    &node.name
                )
                .to_string(),
            ));
        }
        if node.port == 0 {
            return Err(AppError::ConfigValidation(
                t!(
                    "err.config_validation.node_invalid_port",
                    "name",
                    &node.name
                )
                .to_string(),
            ));
        }
        for (field, value) in [
            ("name", node.name.as_str()),
            ("group", node.group.as_str()),
            ("host", node.host.as_str()),
            ("user", node.user.as_str()),
            ("keypath", node.keypath.as_str()),
            ("tags", node.tags.as_str()),
        ] {
            if value.chars().any(char::is_control) {
                return Err(AppError::ConfigValidation(
                    t!(
                        "err.config_validation.node_control_char",
                        "name",
                        &node.name,
                        "field",
                        field
                    )
                    .to_string(),
                ));
            }
        }
        if node
            .jump
            .as_deref()
            .is_some_and(|j| j.chars().any(char::is_control))
        {
            return Err(AppError::ConfigValidation(
                t!(
                    "err.config_validation.node_control_char",
                    "name",
                    &node.name,
                    "field",
                    "jump"
                )
                .to_string(),
            ));
        }
        for rule in &node.forwards {
            crate::ssh::parse_tunnel_rule(rule)?;
        }
    }
    crate::ssh::jump::validate_jump_graph(cfg)?;
    Ok(())
}

pub fn node_matches_filter(node: &Node, filter_key: &str, group_filter: Option<&str>) -> bool {
    if let Some(group) = group_filter.filter(|g| !g.is_empty()) {
        if node.group != group {
            return false;
        }
    }

    let trimmed = filter_key.trim();
    if trimmed.is_empty() {
        return true;
    }

    let name_lc = node.name.to_lowercase();
    let host_lc = node.host.to_lowercase();
    let group_lc = node.group.to_lowercase();
    let tags_lc: Vec<String> = node
        .tags
        .split(',')
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    for word in trimmed.split_whitespace() {
        let word_lc = word.to_lowercase();
        if let Some(tag) = word_lc.strip_prefix('#') {
            if tag.is_empty() {
                continue;
            }
            if !tags_lc.iter().any(|t| t == tag) {
                return false;
            }
        } else if let Some(grp) = word_lc.strip_prefix('@') {
            if grp.is_empty() {
                continue;
            }
            if !group_lc.contains(grp) {
                return false;
            }
        } else if !name_lc.contains(&word_lc) && !host_lc.contains(&word_lc) {
            return false;
        }
    }

    true
}
