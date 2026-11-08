use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Localization manager — loads JSON locale files and provides `t(key)` lookup.
/// Supports simple `{placeholder}` replacement.
#[derive(Debug, Clone)]
pub struct Locale {
    lang: String,
    strings: HashMap<String, String>,
}

impl Locale {
    /// Load a locale from a JSON file path.
    pub fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let content = fs::read_to_string(path)?;
        let data: serde_json::Value = serde_json::from_str(&content)?;
        let lang = data["lang"].as_str().unwrap_or("en").to_string();

        let mut strings = HashMap::new();
        Self::flatten_json(&data, "", &mut strings);

        Ok(Self { lang, strings })
    }

    /// Flatten nested JSON into dot-separated keys.
    fn flatten_json(value: &serde_json::Value, prefix: &str, out: &mut HashMap<String, String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (k, v) in map {
                    let key = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    Self::flatten_json(v, &key, out);
                }
            }
            serde_json::Value::String(s) => {
                out.insert(prefix.to_string(), s.clone());
            }
            _ => {}
        }
    }

    /// Get the language code.
    pub fn lang(&self) -> &str {
        &self.lang
    }

    /// Look up a localized string by key.
    /// Returns the key wrapped in {{ }} if not found.
    pub fn t(&self, key: &str) -> String {
        self.strings
            .get(key)
            .cloned()
            .unwrap_or_else(|| format!("{{{{{key}}}}}"))
    }

    /// Look up and replace `{placeholders}` with values.
    pub fn tf(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut result = self.t(key);
        for (k, v) in args {
            result = result.replace(&format!("{{{k}}}"), v);
        }
        result
    }
}

impl Default for Locale {
    fn default() -> Self {
        Self {
            lang: "en".to_string(),
            strings: HashMap::new(),
        }
    }
}

/// Finds and loads a locale JSON by searching binary directory, project root, and cargo manifest dir.
pub fn find_and_load(lang_code: &str) -> Locale {
    let filename = format!("{lang_code}.json");
    let candidates = [
        // 1. Next to executable: ./locale/{lang}.json
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("locale").join(&filename))),
        // 2. Project root: ./locale/{lang}.json
        Some(PathBuf::from("locale").join(&filename)),
        // 3. Source folder: ./src/locale/{lang}.json
        Some(PathBuf::from("src").join("locale").join(&filename)),
        // 4. Cargo manifest dir (during `cargo run`)
        std::env::var("CARGO_MANIFEST_DIR")
            .ok()
            .map(|d| PathBuf::from(d).join("src").join("locale").join(&filename)),
    ];

    for candidate in candidates.into_iter().flatten() {
        if candidate.exists()
            && let Ok(loc) = Locale::load(&candidate)
        {
            return loc;
        }
    }
    Locale::default()
}

/// Global locale instance — initialized once at startup, can be re-initialized on language switch.
static LOCALE: std::sync::LazyLock<std::sync::RwLock<Arc<Locale>>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(Arc::new(Locale::default())));

/// Initialize or re-initialize the global locale.
pub fn init(locale: Locale) {
    if let Ok(mut current) = LOCALE.write() {
        *current = Arc::new(locale);
    }
}

/// Get the global locale instance (returns English fallback if not initialized).
pub fn locale() -> Arc<Locale> {
    LOCALE.read().unwrap().clone()
}

/// Look up a localized string by key from the global locale.
pub fn t(key: &str) -> String {
    locale().t(key)
}

/// Look up and replace `{placeholders}` with values from the global locale.
pub fn tf(key: &str, args: &[(&str, &str)]) -> String {
    locale().tf(key, args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn test_locale_load_and_t() {
        let dir = std::env::temp_dir();
        let path = dir.join("test_locale_en.json");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(
            f,
            r#"{{
  "lang": "en",
  "hello": "Hello {{name}}",
  "nested": {{ "deep": "Deep value" }}
}}"#
        )
        .unwrap();

        let loc = Locale::load(&path).unwrap();
        assert_eq!(loc.lang, "en");
        assert_eq!(loc.t("nested.deep"), "Deep value");
        assert_eq!(loc.t("missing.key"), "{{missing.key}}");

        let _ = std::fs::remove_file(&path);
    }
}
