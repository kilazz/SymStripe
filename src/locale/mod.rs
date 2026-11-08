use std::collections::HashMap;
use std::sync::Arc;

/// Localization manager
#[derive(Debug, Clone)]
pub struct Locale {
    lang: String,
    strings: HashMap<String, String>,
}

impl Locale {
    pub fn load_from_str(content: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let data: serde_json::Value = serde_json::from_str(content)?;
        let lang = data["lang"].as_str().unwrap_or("en").to_string();

        let mut strings = HashMap::new();
        Self::flatten_json(&data, "", &mut strings);

        Ok(Self { lang, strings })
    }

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

    pub fn lang(&self) -> &str {
        &self.lang
    }

    pub fn t(&self, key: &str) -> String {
        self.strings
            .get(key)
            .cloned()
            .unwrap_or_else(|| format!("{{{{{key}}}}}"))
    }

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

pub fn find_and_load(lang_code: &str) -> Locale {
    let json_content = match lang_code {
        "ru" => include_str!("../../locales/ru.json"),
        _ => include_str!("../../locales/en.json"),
    };

    Locale::load_from_str(json_content).unwrap_or_default()
}

static LOCALE: std::sync::LazyLock<std::sync::RwLock<Arc<Locale>>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(Arc::new(Locale::default())));

pub fn init(locale: Locale) {
    if let Ok(mut current) = LOCALE.write() {
        *current = Arc::new(locale);
    }
}

pub fn locale() -> Arc<Locale> {
    LOCALE.read().unwrap().clone()
}

pub fn t(key: &str) -> String {
    locale().t(key)
}

pub fn tf(key: &str, args: &[(&str, &str)]) -> String {
    locale().tf(key, args)
}
