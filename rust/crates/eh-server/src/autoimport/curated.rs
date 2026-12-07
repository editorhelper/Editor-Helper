use std::sync::LazyLock;

use serde::Deserialize;

use crate::storage::{ResourceLink, ResourceRecord};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginProfile {
    pub title: String,
    pub aliases: Vec<String>,
    pub author: String,
    pub kind: String,
    pub application: String,
    pub icon_key: String,
    pub short: String,
    pub details: String,
    pub features: Vec<String>,
    pub compatibility: String,
    pub instructions: String,
    pub sources: Vec<String>,
}

pub static PROFILES: LazyLock<Vec<PluginProfile>> =
    LazyLock::new(|| serde_json::from_str(include_str!("plugin_profiles.json")).expect("validated plugin profiles"));

pub fn find(title: &str) -> Option<&'static PluginProfile> {
    let key = super::profiles::squash(title);
    PROFILES.iter().find(|p| super::profiles::squash(&p.title) == key || p.aliases.iter().any(|a| super::profiles::squash(a) == key))
}

impl PluginProfile {
    pub fn description(&self, versions: &[String]) -> String {
        let features = self.features.iter().map(|f| format!("- {f}")).collect::<Vec<_>>().join("\n");
        format!("**{}** — {}\n\n{}\n\n**Основные возможности:**\n{}\n\n{}\n\n**Совместимость:** {}\n\n**Установка:** {}\n\n**Разработчик:** {}\n\n**Платформа:** Windows",
            self.title, self.short.chars().next().map(|c| c.to_lowercase().collect::<String>() + &self.short[c.len_utf8()..]).unwrap_or_default(), self.details, features,
            super::profiles::versions_line(&self.title, versions), self.compatibility, self.instructions, self.author)
    }

    pub fn annotate(&self, record: &mut ResourceRecord) {
        record.documentation_url = self.sources.first().cloned();
        record.links = self
            .sources
            .iter()
            .enumerate()
            .map(|(i, url)| ResourceLink {
                label: if i == 0 {
                    "Описание разработчика".into()
                } else {
                    "Документация и совместимость".into()
                },
                url: url.clone(),
                label_en: None,
            })
            .collect();
        record.extra.insert("compatibilityEvidence".into(), serde_json::json!({"summary":self.compatibility,"sources":self.sources,"checkedAt":"2026-12-03"}));
        record.extra.insert("features".into(), serde_json::json!(self.features));
        record.extra.insert("installationInstructions".into(), serde_json::json!(self.instructions));
    }
}
