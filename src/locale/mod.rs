use std::collections::HashMap;
use std::sync::Arc;
use std::sync::RwLock;

/// Localization manager backed by Gettext .po files
#[derive(Debug, Clone, Default)]
pub struct Locale {
    lang: String,
    translations: HashMap<String, String>,
}

impl Locale {
    pub fn lang(&self) -> &str {
        &self.lang
    }

    pub fn t(&self, key: &str) -> String {
        self.translations
            .get(key)
            .cloned()
            .unwrap_or_else(|| key.to_string())
    }

    pub fn tf(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut result = self.t(key);
        for (k, v) in args {
            result = result.replace(&format!("{{{k}}}"), v);
        }
        result
    }

    /// Parse a simple Gettext .po file (supports multi-line string continuations)
    pub fn load_po(lang_code: &str, po_content: &str) -> Self {
        let mut translations = HashMap::new();
        let mut current_msgid: Option<String> = None;
        let mut current_msgstr: Option<String> = None;

        for raw_line in po_content.lines() {
            let line = raw_line.trim();

            // Skip comments and empty lines
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            if line.starts_with("msgid ") {
                // Flush previous entry
                if let (Some(msgid), Some(msgstr)) = (current_msgid.take(), current_msgstr.take())
                    && !msgid.is_empty()
                {
                    translations.insert(msgid, msgstr);
                }
                current_msgid = Some(extract_quoted(line));
                current_msgstr = Some(String::new());
            } else if line.starts_with("msgstr ") {
                current_msgstr = Some(extract_quoted(line));
            } else if line.starts_with('"') {
                // Continuation of the previous string (msgid or msgstr)
                let content = extract_quoted(line);
                if current_msgid.is_some() && current_msgstr.is_none() {
                    // msgid continuation
                    if let Some(ref mut id) = current_msgid {
                        id.push_str(&content);
                    }
                } else if let Some(ref mut s) = current_msgstr {
                    s.push_str(&content);
                }
            }
        }

        // Flush last entry
        if let (Some(msgid), Some(msgstr)) = (current_msgid.take(), current_msgstr.take())
            && !msgid.is_empty()
        {
            translations.insert(msgid, msgstr);
        }

        Locale {
            lang: lang_code.to_string(),
            translations,
        }
    }
}

fn extract_quoted(line: &str) -> String {
    let start = line.find('"').unwrap_or(0);
    let end = line.rfind('"').unwrap_or(start);
    if end > start {
        line[start + 1..end].to_string()
    } else {
        String::new()
    }
}

static LOCALE: RwLock<Option<Arc<Locale>>> = RwLock::new(None);

pub fn find_and_load(lang_code: &str) -> Locale {
    let po_content = match lang_code {
        "ru" => include_str!("../../po/ru/LC_MESSAGES/SymStripe.po"),
        // English: keys are English source strings returned as-is
        _ => "",
    };
    Locale::load_po(lang_code, po_content)
}

pub fn init(locale: Locale) {
    if let Ok(mut current) = LOCALE.write() {
        *current = Some(Arc::new(locale));
    }
}

pub fn locale() -> Arc<Locale> {
    LOCALE
        .read()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(|| Arc::new(Locale::default()))
}

pub fn t(key: &str) -> String {
    locale().t(key)
}

pub fn tf(key: &str, args: &[(&str, &str)]) -> String {
    locale().tf(key, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_english_returns_key_when_no_translation() {
        let loc = Locale::load_po("en", "");
        assert_eq!(loc.t("Any Key"), "Any Key");
        assert_eq!(loc.tf("Hello {name}", &[("name", "World")]), "Hello World");
    }

    #[test]
    fn test_ru_translation_loaded_from_po() {
        let po = r#"msgid ""
msgstr ""
"Language: ru\n"
"Content-Type: text/plain; charset=UTF-8\n"

msgid "Ready for analysis."
msgstr "Готов к анализу."

msgid "Storage policy changed to: {policy}"
msgstr "Политика хранения изменена на: {policy}"

msgid "Mount Pool ({drive})"
msgstr "Смонтировать пул ({drive})"
"#;
        let loc = Locale::load_po("ru", po);
        assert_eq!(loc.lang(), "ru");
        assert_eq!(loc.t("Ready for analysis."), "Готов к анализу.");
        assert_eq!(
            loc.tf(
                "Storage policy changed to: {policy}",
                &[("policy", "RAID-0")]
            ),
            "Политика хранения изменена на: RAID-0"
        );
        assert_eq!(
            loc.tf("Mount Pool ({drive})", &[("drive", "E:")]),
            "Смонтировать пул (E:)"
        );
    }

    #[test]
    fn test_fallback_to_key_when_missing() {
        let po = r#"msgid ""
msgstr ""
"Language: ru\n"

msgid "Only this one"
msgstr "Только этот"
"#;
        let loc = Locale::load_po("ru", po);
        assert_eq!(loc.t("Missing Key"), "Missing Key");
    }
}
