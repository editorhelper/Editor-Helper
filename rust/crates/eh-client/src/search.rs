//! Поиск по названию на вкладках (перенос CatalogSearch.cs): без учёта регистра,
//! «ё» = «е», несколько слов — все должны встретиться. Версии одной программы идут
//! подряд от новой к старой, группа стоит на месте самой свежей.

use std::collections::HashMap;

use crate::card_versions::{base_title, sort_key, version_token};
use crate::model::Resource;

pub fn normalize(text: &str) -> String {
    text.trim().to_lowercase().replace('ё', "е")
}

pub fn matches(resource: &Resource, query: &str) -> bool {
    let terms: Vec<String> = normalize(query).split(' ').filter(|t| !t.is_empty()).map(str::to_string).collect();
    let title = normalize(&resource.title);
    terms.iter().all(|t| title.contains(t.as_str()))
}

pub fn filter(resources: &[Resource], query: &str) -> Vec<Resource> {
    let ordered = order(resources);
    if normalize(query).is_empty() {
        return ordered;
    }
    ordered.into_iter().filter(|r| matches(r, query)).collect()
}

pub fn order(resources: &[Resource]) -> Vec<Resource> {
    // Группы в порядке первого появления, как GroupBy в LINQ
    let mut keys: Vec<String> = vec![];
    let mut groups: HashMap<String, Vec<(Resource, Option<String>)>> = HashMap::new();
    for r in resources {
        let token = version_token(&r.title, Some(&r.version));
        let key = match &token {
            None => format!("id:{}", r.id),
            Some(_) => format!("{}|{}|{}", r.application, r.resource_type().as_str(), base_title(&r.title)),
        };
        if !groups.contains_key(&key) {
            keys.push(key.clone());
        }
        groups.entry(key).or_default().push((r.clone(), token));
    }
    let mut ordered: Vec<Vec<(Resource, Option<String>)>> = keys.into_iter().map(|k| groups.remove(&k).unwrap()).collect();
    // Стабильная сортировка: свежая группа выше, при равенстве — по названию
    ordered.sort_by(|a, b| {
        let ma = a.iter().map(|x| x.0.published_at).max();
        let mb = b.iter().map(|x| x.0.published_at).max();
        mb.cmp(&ma).then_with(|| a[0].0.title.to_lowercase().cmp(&b[0].0.title.to_lowercase()))
    });
    let mut out = vec![];
    for mut g in ordered {
        if g.len() > 1 {
            g.sort_by(|a, b| {
                let ka = sort_key(a.1.as_deref().unwrap_or(""));
                let kb = sort_key(b.1.as_deref().unwrap_or(""));
                kb.cmp(&ka).then_with(|| b.0.published_at.cmp(&a.0.published_at))
            });
        }
        out.extend(g.into_iter().map(|x| x.0));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ResourceType;

    fn r(id: &str, title: &str, day: u32) -> Resource {
        Resource {
            id: id.into(),
            title: title.into(),
            application: "After Effects".into(),
            kind: Some(ResourceType::Program),
            published_at: chrono::DateTime::parse_from_rfc3339(&format!("2026-01-{day:02}T00:00:00Z")).unwrap().into(),
            ..Default::default()
        }
    }

    #[test]
    fn versions_group_newest_first() {
        let list = vec![r("a", "Ёлка", 1), r("ae20", "Adobe After Effects 2020", 5), r("b", "Beta", 3), r("ae24", "Adobe After Effects 2024", 2)];
        let ids: Vec<String> = order(&list).into_iter().map(|x| x.id).collect();
        assert_eq!(ids, vec!["ae24", "ae20", "b", "a"]);
        assert_eq!(filter(&list, "елка").len(), 1, "ё = е");
        assert_eq!(filter(&list, "effects 2020").len(), 1);
        assert_eq!(filter(&list, "  ").len(), 4);
    }
}
