use serde_json::Value;
use std::path::PathBuf;
use std::sync::RwLock;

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
        let strings = Self::load_locale(locale)?;
        let i18n = I18n {
            locale: locale.to_string(),
            strings,
        };
        let mut guard = I18N.write().unwrap();
        *guard = Some(i18n);
        Ok(())
    }

    /// 获取当前 locale。
    pub fn locale() -> String {
        I18N.read()
            .unwrap()
            .as_ref()
            .map(|i| i.locale.clone())
            .unwrap_or_default()
    }

    /// 查找键并返回对应字符串，支持 `{key}` 格式的参数替换。
    pub fn t(key: &str, args: &[(String, String)]) -> String {
        let guard = I18N.read().unwrap();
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
        // 1. 优先尝试外部文件（允许用户自定义覆盖）
        let mut candidates: Vec<PathBuf> = vec![
            PathBuf::from(format!("locales/{locale}.json")),
            PathBuf::from(format!("./locales/{locale}.json")),
        ];
        // 可执行文件同目录
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join(format!("locales/{locale}.json")));
            }
        }

        for path in &candidates {
            if path.is_file() {
                if let Ok(content) = std::fs::read_to_string(path) {
                    if let Ok(v) = serde_json::from_str(&content) {
                        return Ok(v);
                    }
                }
            }
        }

        // 2. 回退到编译时嵌入的语言包（打包安装后也能正常工作）
        let embedded = match locale {
            "zh-CN" | "zh" => Some(include_str!("../locales/zh-CN.json")),
            _ => Some(include_str!("../locales/en-US.json")),
        };
        if let Some(content) = embedded {
            return serde_json::from_str(content).map_err(Into::into);
        }
        Err(format!("locale not found for {locale}").into())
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
