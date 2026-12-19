//! Linux 环境下的系统界面语言读取（macOS/Windows 由平台原生 API 提供）。
//!
//! 只读 `LC_ALL` / `LC_MESSAGES` / `LANG` / `LANGUAGE` 环境变量，不调用系统配置服务。
//! 返回按优先级排列的 BCP-47 风格语言标签（如 `zh-CN`），供
//! [`oink_agent::config::UiLanguage::resolve`] 之类调用方使用。

/// 把 POSIX locale 名称（如 `zh_CN.UTF-8@euro`）规范化为 `zh-CN`。
fn normalize(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let name = value.split(['.', '@']).next().unwrap_or(value);
    if name.eq_ignore_ascii_case("C") || name.eq_ignore_ascii_case("POSIX") {
        return None;
    }
    Some(name.replace('_', "-"))
}

/// 读取环境变量里的首选界面语言列表。
pub fn preferred_languages() -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |value: &str| {
        if let Some(tag) = normalize(value)
            && !out.iter().any(|existing| existing == &tag)
        {
            out.push(tag);
        }
    };
    for key in ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
        let Ok(value) = std::env::var(key) else {
            continue;
        };
        if key == "LANGUAGE" {
            for part in value.split(':') {
                push(part);
            }
        } else {
            push(&value);
        }
    }
    out
}

/// 仅用于 Linux 的便捷包装：取首个系统语言标签，没有则返回空串。
pub fn system_language() -> String {
    preferred_languages().into_iter().next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn normalizes_posix_locale() {
        assert_eq!(normalize("zh_CN.UTF-8").as_deref(), Some("zh-CN"));
        assert_eq!(normalize("ja_JP.utf8@euro").as_deref(), Some("ja-JP"));
        assert_eq!(normalize("C.UTF-8"), None);
        assert_eq!(normalize("POSIX"), None);
        assert_eq!(normalize(""), None);
    }
}
