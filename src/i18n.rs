use serde_json::Value;
use std::sync::RwLock;

fn normalize_locale(locale: &str) -> &'static str {
    match locale.trim() {
        "zh-CN" | "zh" => "zh-CN",
        _ => "en-US",
    }
}

/// 全局 i18n 单例，存储已加载的语言包。
/// 使用 RwLock 以支持运行时重新加载语言。
static I18N: RwLock<Option<I18n>> = RwLock::new(None);

/// i18n 管理器。
pub struct I18n {
    locale: String,
    strings: Value,
}

impl I18n {
    /// 初始化或重新加载全局 i18n，从 `locales/{locale}.json` 加载语言包。
    /// 搜索路径：当前工作目录下的 `locales/`，以及可执行文件同目录下的 `locales/`。
    pub fn init(locale: &str) -> Result<(), Box<dyn std::error::Error>> {
        let canonical = normalize_locale(locale);
        let strings = Self::load_locale(canonical)?;
        let i18n = I18n {
            locale: canonical.to_string(),
            strings,
        };
        let mut guard = I18N.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(i18n);
        Ok(())
    }

    /// 获取当前 locale。
    pub fn locale() -> String {
        I18N.read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|i| i.locale.clone())
            .unwrap_or_default()
    }

    /// 查找键并返回对应字符串，支持 `{key}` 格式的参数替换。
    pub fn t(key: &str, args: &[(String, String)]) -> String {
        let guard = I18N.read().unwrap_or_else(|e| e.into_inner());
        let Some(i18n) = guard.as_ref() else {
            return key.to_string();
        };
        let mut result = i18n
            .strings
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or(key)
            .to_string();
        // Replace named placeholders {name} first
        for (k, v) in args {
            result = result.replace(&format!("{{{k}}}"), v);
        }
        // Replace positional placeholders {} in order of args
        // Use numeric keys "0", "1", "2"... to match positional args
        for (i, (_, v)) in args.iter().enumerate() {
            result = result.replacen("{}", v, 1);
            let _ = i;
        }
        result
    }

    fn load_locale(locale: &str) -> Result<Value, Box<dyn std::error::Error>> {
        // Only load external locale files from the executable directory, never from
        // the untrusted current working directory or path-like locale strings.
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let path = dir.join("locales").join(format!("{locale}.json"));
                if path.is_file() {
                    if let Ok(content) = std::fs::read_to_string(&path) {
                        if let Ok(v) = serde_json::from_str(&content) {
                            return Ok(v);
                        }
                    }
                }
            }
        }

        // Fallback to compile-time embedded locale packs.
        let embedded = match locale {
            "zh-CN" => include_str!("../locales/zh-CN.json"),
            _ => include_str!("../locales/en-US.json"),
        };
        serde_json::from_str(embedded).map_err(Into::into)
    }
}

/// 便捷宏：`t!("key")` 或 `t!("key", "arg1", "val1", "arg2", "val2")`。
#[macro_export]
macro_rules! t {
    ($key:expr) => {
        $crate::i18n::I18n::t($key, &[])
    };
    ($key:expr, $($k:expr),*) => {
        {
            let mut args = Vec::new();
            let mut iter = [$($k.to_string()),*].into_iter();
            while let Some(k) = iter.next() {
                if let Some(v) = iter.next() {
                    args.push((k, v));
                }
            }
            $crate::i18n::I18n::t($key, &args)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_t_returns_key_when_not_initialized() {
        assert_eq!(I18n::t("ui.node_saved", &[]), "ui.node_saved");
    }
}
