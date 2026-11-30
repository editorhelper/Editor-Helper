//! Сообщения канала → ресурсы (единицы импорта). Правила:
//!  • альбом (общий `grouped_id`) — один пост; подпись может стоять у любого сообщения;
//!  • текст или картинка отдельным сообщением прямо перед файлами без подписи — их описание;
//!  • тома, догруженные отдельным постом (part3 после part1–2), присоединяются к своему набору;
//!  • альбом, где лежат разные продукты или разные версии (Red Giant и Universe, Deep Glow 1.6
//!    и 2), делится на ресурсы — по одному на установщик или архив;
//!  • активаторы, кряки и файлы лицензий из ресурса исключаются; пост только из них — блокируется.
//! Ключ ресурса — канал и номер сообщения его первого файла: он не меняется при повторных
//! обходах и уникален (в сообщении один документ).

use std::collections::HashSet;

use sha2::{Digest, Sha256};

use eh_shared::build_info::{self, find_version, product_from_title, readable_file_name};
use eh_shared::package_plan::plan;

use super::model::Excluded;
use crate::storage::PackageFile;
use crate::telegram::posts::{message_url, ChannelMessage};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Unit {
    pub key: String,
    pub message_ids: Vec<i32>,
    pub grouped_id: Option<i64>,
    pub text: String,
    pub files: Vec<PackageFile>,
    pub excluded: Vec<Excluded>,
    pub photo_message: Option<i32>,
    /// Время последнего сообщения ресурса (по нему ждём догрузку частей).
    pub date: i64,
    pub edit: i64,
    /// Подпись версии для ресурса из разделённого альбома («AE 2025», «2 1.0.1»).
    pub variant: Option<String>,
    /// Название продукта для ресурса из разделённого альбома.
    pub product_hint: Option<String>,
    /// Ресурс целиком из запрещённых файлов: причина.
    pub blocked: Option<String>,
    pub split: bool,
}

impl Unit {
    pub fn fingerprint(&self) -> String {
        let mut files: Vec<String> = self.files.iter().map(|f| format!("{}:{}:{}", f.document_id, f.size_bytes, f.name)).collect();
        files.sort();
        let excluded: Vec<&str> = self.excluded.iter().map(|e| e.name.as_str()).collect();
        let mut h = Sha256::new();
        h.update(files.join("|"));
        h.update(b"#");
        h.update(excluded.join("|"));
        h.update(b"#");
        h.update(self.text.trim());
        h.update(b"#");
        h.update(self.edit.to_string());
        h.update(self.variant.clone().unwrap_or_default());
        hex::encode(&h.finalize()[..10])
    }

    pub fn post_url(&self, chat: &str) -> String {
        message_url(chat, self.files.first().map(|f| f.message_id as i32).or(self.message_ids.first().copied()).unwrap_or(0))
    }
}

/// Пост: одно сообщение или альбом.
#[derive(Debug, Clone, Default)]
struct Post {
    ids: Vec<i32>,
    grouped: Option<i64>,
    text: String,
    files: Vec<PackageFile>,
    photo: Option<i32>,
    date: i64,
    edit: i64,
}

/// Текст без хэштегов, в котором почти нет букв («ц», «w», «.»), за описание не считается.
pub fn is_junk(text: &str) -> bool {
    let letters: usize = text.split_whitespace().filter(|w| !w.starts_with('#')).map(|w| w.chars().filter(|c| c.is_alphabetic()).count()).sum();
    letters < 6
}

fn join_text(a: &str, b: &str) -> String {
    match (a.trim().is_empty(), b.trim().is_empty()) {
        (true, _) => b.trim().to_string(),
        (_, true) => a.trim().to_string(),
        _ => format!("{}\n\n{}", a.trim(), b.trim()),
    }
}

fn posts_of(messages: &[ChannelMessage]) -> Vec<Post> {
    let mut sorted: Vec<&ChannelMessage> = messages.iter().collect();
    sorted.sort_by_key(|m| m.id);
    let mut posts: Vec<Post> = vec![];
    for m in sorted {
        let same_album = m.grouped_id.is_some() && posts.last().is_some_and(|p| p.grouped == m.grouped_id);
        if !same_album {
            posts.push(Post { grouped: m.grouped_id, ..Default::default() });
        }
        let p = posts.last_mut().unwrap();
        p.ids.push(m.id);
        if !m.text.trim().is_empty() {
            p.text = join_text(&p.text, &m.text);
        }
        p.files.extend(m.files.iter().cloned());
        if m.has_photo && p.photo.is_none() {
            p.photo = Some(m.id);
        }
        p.date = p.date.max(m.date);
        p.edit = p.edit.max(m.edit_date.unwrap_or(0));
    }
    posts
}

/// Имя тома, который не может быть первым: part2+ или .r00+.
fn continuation_volume(name: &str) -> bool {
    let l = name.to_lowercase();
    if let Some(rest) = l.strip_suffix(".rar") {
        if let Some((_, n)) = rest.rsplit_once(".part") {
            return n.parse::<u32>().is_ok_and(|n| n > 1);
        }
        return false;
    }
    l.rsplit_once(".r").is_some_and(|(_, n)| n.len() >= 2 && n.len() <= 3 && n.chars().all(|c| c.is_ascii_digit()))
}

fn bases(files: &[PackageFile]) -> Vec<String> {
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    plan(&names, "auto", None).archives.iter().map(|a| a.base_name.to_lowercase()).collect()
}

const PLATFORM_WORDS: [&str; 14] = ["win", "win64", "win32", "windows", "x64", "x86", "setup", "installer", "install", "full", "final", "multilingual", "gui", "64bit"];
const PAYLOAD_EXT: [&str; 7] = [".aex", ".jsx", ".jsxbin", ".zxp", ".ffx", ".8bf", ".plugin"];

fn has_any_ext(name: &str, exts: &[&str]) -> bool {
    let l = name.to_lowercase();
    exts.iter().any(|e| l.ends_with(e))
}

/// Файлы поста по «установочным единицам»: каждый архивный набор, каждый установщик,
/// все свободные файлы плагина вместе. Прочее (readme, картинки) — к первой единице.
fn installables(files: &[PackageFile]) -> Vec<Vec<PackageFile>> {
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    let p = plan(&names, "auto", None);
    let by_name = |n: &str| files.iter().find(|f| f.name.eq_ignore_ascii_case(n)).cloned();
    let mut groups: Vec<Vec<PackageFile>> = vec![];
    let mut used: HashSet<String> = HashSet::new();
    for set in &p.archives {
        let g: Vec<PackageFile> = set.volumes.iter().filter_map(|v| by_name(v)).collect();
        for f in &g {
            used.insert(f.name.to_lowercase());
        }
        if !g.is_empty() {
            groups.push(g);
        }
    }
    for f in files {
        if !used.contains(&f.name.to_lowercase()) && has_any_ext(&f.name, &[".exe", ".msi"]) {
            used.insert(f.name.to_lowercase());
            groups.push(vec![f.clone()]);
        }
    }
    let payload: Vec<PackageFile> = files.iter().filter(|f| !used.contains(&f.name.to_lowercase()) && has_any_ext(&f.name, &PAYLOAD_EXT)).cloned().collect();
    for f in &payload {
        used.insert(f.name.to_lowercase());
    }
    if !payload.is_empty() {
        groups.push(payload);
    }
    let rest: Vec<PackageFile> = files.iter().filter(|f| !used.contains(&f.name.to_lowercase())).cloned().collect();
    match groups.first_mut() {
        Some(g) => g.extend(rest),
        None if !rest.is_empty() => groups.push(rest),
        None => {}
    }
    groups.sort_by_key(|g| g.iter().map(|f| f.message_id).min().unwrap_or(0));
    groups
}

fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()
}

/// Решение о делении поста и подписи версий для частей.
fn split_post(groups: &[Vec<PackageFile>]) -> Option<Vec<(Option<String>, Option<String>)>> {
    if groups.len() < 2 {
        return None;
    }
    let readable: Vec<String> = groups.iter().map(|g| readable_file_name(&g[0].name)).collect();
    let products: Vec<Option<String>> = readable.iter().map(|r| product_from_title(r)).collect();
    let versions: Vec<Option<String>> = readable.iter().map(|r| find_version(r).0).collect();
    if versions.iter().all(|v| v.is_none()) {
        return None; // «Main.rar + Extras.zip»: части одной сборки
    }
    let distinct_products: HashSet<String> = products.iter().map(|p| squash(p.as_deref().unwrap_or(""))).collect();
    let distinct_versions: HashSet<Option<String>> = versions.iter().cloned().collect();
    if distinct_products.len() < 2 && distinct_versions.len() < 2 {
        return None;
    }
    // Общее начало названий («Boris FX Sapphire» у AE/OFX/PS) — один продукт, если
    // различаются только короткие пометки хоста
    let words: Vec<Vec<String>> = products.iter().map(|p| p.as_deref().unwrap_or("").split_whitespace().map(str::to_string).collect()).collect();
    let mut common = 0;
    while words.iter().all(|w| w.len() > common) && words.iter().all(|w| w[common].eq_ignore_ascii_case(&words[0][common])) {
        common += 1;
    }
    let shared_product = (common >= 2 && words.iter().all(|w| w[common..].iter().all(|t| t.chars().count() <= 4)))
        .then(|| words[0][..common].join(" "));
    // Слова каждой части после названия продукта, без платформы
    let tails: Vec<Vec<String>> = readable
        .iter()
        .zip(&products)
        .map(|(r, p)| {
            let name_words = shared_product.as_deref().or(p.as_deref()).unwrap_or("").split_whitespace().count();
            r.split_whitespace()
                .skip(name_words)
                .filter(|t| !PLATFORM_WORDS.contains(&t.to_lowercase().as_str()))
                .map(|t| t.strip_prefix('v').or_else(|| t.strip_prefix('V')).filter(|x| x.starts_with(|c: char| c.is_ascii_digit())).unwrap_or(t).to_string())
                .collect()
        })
        .collect();
    let common_tokens: HashSet<String> =
        tails[0].iter().filter(|t| tails.iter().all(|other| other.iter().any(|o| o.eq_ignore_ascii_case(t)))).map(|t| t.to_lowercase()).collect();
    let mut out = vec![];
    for (i, tail) in tails.iter().enumerate() {
        let own: Vec<&String> = tail.iter().filter(|t| !common_tokens.contains(&t.to_lowercase())).collect();
        let mut label = own.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" ");
        if let Some(v) = &versions[i] {
            if !label.split_whitespace().any(|t| t == v) {
                label = if label.is_empty() { v.clone() } else { format!("{v} {label}") };
            }
        }
        let product = shared_product.clone().or_else(|| products[i].clone());
        out.push(((!label.is_empty()).then_some(label), product));
    }
    Some(out)
}

const BLOCK_REASON: &str = "Активатор, кряк или файл лицензии: Editor Helper такие файлы не импортирует и не запускает.";

/// Сообщения → ресурсы.
pub fn units(messages: &[ChannelMessage], chat: &str) -> Vec<Unit> {
    let mut posts = posts_of(messages);

    // Описание отдельным сообщением перед файлами без подписи
    let mut i = 0;
    while i + 1 < posts.len() {
        let (head, tail) = posts.split_at_mut(i + 1);
        let (desc, next) = (&head[i], &mut tail[0]);
        if desc.files.is_empty() && !next.files.is_empty() && is_junk(&next.text) && (!is_junk(&desc.text) || desc.photo.is_some()) {
            let gap = next.date - desc.date;
            if (0..=900).contains(&gap) {
                next.text = join_text(&desc.text, &next.text);
                let mut ids = desc.ids.clone();
                ids.extend(next.ids.iter().copied());
                next.ids = ids;
                if next.photo.is_none() {
                    next.photo = desc.photo;
                }
            }
        }
        i += 1;
    }
    posts.retain(|p| !p.files.is_empty());

    // Догруженные тома — к своему набору
    let mut merged: Vec<Post> = vec![];
    for p in posts {
        let continuation = p.files.iter().all(|f| continuation_volume(&f.name));
        if continuation {
            let mine = bases(&p.files);
            let start = merged.len().saturating_sub(50);
            if let Some(q) = merged[start..].iter_mut().rev().find(|q| bases(&q.files).iter().any(|b| mine.contains(b))) {
                let names: HashSet<String> = q.files.iter().map(|f| f.name.to_lowercase()).collect();
                q.files.extend(p.files.into_iter().filter(|f| !names.contains(&f.name.to_lowercase())));
                q.ids.extend(p.ids);
                if !is_junk(&p.text) {
                    q.text = join_text(&q.text, &p.text);
                }
                q.date = q.date.max(p.date);
                q.edit = q.edit.max(p.edit);
                continue;
            }
        }
        merged.push(p);
    }

    let mut out = vec![];
    for p in merged {
        let (excluded, usable): (Vec<PackageFile>, Vec<PackageFile>) = p.files.iter().cloned().partition(|f| build_info::is_license_tool(&f.name));
        let mut excluded: Vec<Excluded> = excluded.iter().map(|f| Excluded { name: f.name.clone(), reason: BLOCK_REASON.into() }).collect();
        // Опасные файлы (двойное расширение, .scr…) тоже не попадают в ресурс
        let (danger, usable): (Vec<PackageFile>, Vec<PackageFile>) =
            usable.into_iter().partition(|f| build_info::inspect_file(&f.name).is_some_and(|x| x.severity == build_info::Severity::Block));
        for f in &danger {
            excluded.push(Excluded { name: f.name.clone(), reason: build_info::inspect_file(&f.name).map(|x| x.reason).unwrap_or_default() });
        }
        let base = Unit {
            message_ids: p.ids.clone(),
            grouped_id: p.grouped,
            text: p.text.clone(),
            photo_message: p.photo,
            date: p.date,
            edit: p.edit,
            ..Default::default()
        };
        if usable.is_empty() {
            let first = p.files.iter().map(|f| f.message_id as i32).min().unwrap_or(p.ids[0]);
            out.push(Unit {
                key: format!("{chat}/{first}"),
                files: vec![],
                excluded,
                blocked: Some(if danger.is_empty() { BLOCK_REASON.into() } else { "Опасные файлы: пост не импортируется.".into() }),
                ..base
            });
            continue;
        }
        let groups = installables(&usable);
        match split_post(&groups) {
            None => {
                let first = usable.iter().map(|f| f.message_id as i32).min().unwrap_or(p.ids[0]);
                out.push(Unit { key: format!("{chat}/{first}"), files: usable, excluded, ..base });
            }
            Some(labels) => {
                for (g, (variant, product)) in groups.into_iter().zip(labels) {
                    let first = g.iter().map(|f| f.message_id as i32).min().unwrap_or(p.ids[0]);
                    out.push(Unit {
                        key: format!("{chat}/{first}"),
                        files: g,
                        excluded: excluded.clone(),
                        variant,
                        product_hint: product,
                        split: true,
                        ..base.clone()
                    });
                }
            }
        }
    }
    out.sort_by_key(|u| u.files.first().map(|f| f.message_id).unwrap_or(0).max(u.message_ids.first().copied().unwrap_or(0) as i64));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: i32, group: Option<i64>, text: &str, file: Option<(&str, i64)>) -> ChannelMessage {
        ChannelMessage {
            id,
            grouped_id: group,
            date: 1000 + id as i64,
            text: text.into(),
            files: file
                .map(|(n, s)| vec![PackageFile { name: n.into(), size_bytes: s, message_id: id as i64, chat_id: Some("c:1".into()), document_id: 500 + id as i64, sha256: None }])
                .unwrap_or_default(),
            ..Default::default()
        }
    }

    #[test]
    fn albums_volumes_and_descriptions() {
        let m = vec![
            msg(13, None, "Adobe After Effects 2020", Some(("Adobe After Effects 2020.exe", 10))),
            msg(19, Some(7), "", Some(("Adobe After Effects 2026.part1.rar", 30))),
            msg(20, Some(7), "Adobe After Effects 2026", Some(("Adobe After Effects 2026.part2.rar", 20))),
            // Описание отдельным сообщением, файл без подписи
            msg(30, None, "Element 3D — 3D-плагин для After Effects", None),
            msg(31, None, "ц", Some(("Element 3D 2.2.3.zip", 5))),
            // Том, догруженный отдельно
            msg(40, None, "Pack", Some(("Pack.part1.rar", 30))),
            msg(41, None, "", Some(("Pack.part2.rar", 3))),
            msg(50, None, "просто новость без файлов", None),
        ];
        let u = units(&m, "c:1");
        assert_eq!(u.len(), 4, "{u:#?}");
        assert_eq!(u[0].key, "c:1/13");
        assert_eq!((u[1].key.as_str(), u[1].files.len(), u[1].text.as_str()), ("c:1/19", 2, "Adobe After Effects 2026"));
        assert_eq!(u[2].key, "c:1/31");
        assert!(u[2].text.contains("Element 3D — 3D-плагин"), "описание из соседнего сообщения: {:?}", u[2].text);
        assert_eq!(u[2].message_ids, vec![30, 31]);
        assert_eq!(u[3].files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), vec!["Pack.part1.rar", "Pack.part2.rar"]);
        assert_eq!(u[3].message_ids, vec![40, 41]);
        // Отпечаток устойчив и меняется вместе с файлами
        let again = units(&m, "c:1");
        assert_eq!(u[1].fingerprint(), again[1].fingerprint());
        let mut changed = m.clone();
        changed[2].files[0].size_bytes = 21;
        assert_ne!(units(&changed, "c:1")[1].fingerprint(), u[1].fingerprint());
    }

    #[test]
    fn albums_of_different_products_and_versions_are_split() {
        let m = vec![
            msg(57, Some(1), "", Some(("RedGiant-2026.1.0-Win.exe", 10))),
            msg(58, Some(1), "Red Giant + Universe — набор плагинов", Some(("Universe-2026.0.1_Win.exe", 10))),
            msg(61, Some(2), "", Some(("Deep Glow 2.rar", 1))),
            msg(62, Some(2), "", Some(("Deep Glow 2 1.0.1.rar", 1))),
            msg(63, Some(2), "Deep Glow — плагин свечения", Some(("Deep Glow v1.6 Win.rar", 1))),
            msg(66, Some(3), "", Some(("Maxon_App_2026.0.0_Win.exe", 1))),
            msg(67, Some(3), "", Some(("RedGiant-2026.0.0-Win.exe", 1))),
            msg(69, Some(3), "применяем activation service unlocker", Some(("RedGiant Activation Service Unlocker 2026.0.0.exe", 1))),
            msg(71, Some(4), "", Some(("Boris FX Sapphire AE 2025 CE.exe", 1))),
            msg(72, Some(4), "", Some(("Boris FX Sapphire OFX 2025 CE.exe", 1))),
            msg(73, Some(4), "репак от team v.r.", Some(("Boris FX Sapphire PS 2025 CE.exe", 1))),
            msg(80, Some(5), "Pack 2024", Some(("Main.rar", 1))),
            msg(81, Some(5), "", Some(("Extras.zip", 1))),
        ];
        let u = units(&m, "c:1");
        let view: Vec<(String, Option<String>, Option<String>)> =
            u.iter().map(|x| (x.key.clone(), x.product_hint.clone(), x.variant.clone())).collect();
        let find = |k: &str| view.iter().find(|v| v.0 == k).unwrap_or_else(|| panic!("{k}: {view:#?}")).clone();
        assert_eq!(find("c:1/57"), ("c:1/57".into(), Some("RedGiant".into()), Some("2026.1.0".into())));
        assert_eq!(find("c:1/58"), ("c:1/58".into(), Some("Universe".into()), Some("2026.0.1".into())));
        assert_eq!(find("c:1/61").2.as_deref(), Some("2"));
        assert!(matches!(find("c:1/62").2.as_deref(), Some("2 1.0.1") | Some("1.0.1 2")), "{view:#?}");
        assert_eq!(find("c:1/63").2.as_deref(), Some("1.6"));
        assert_eq!(find("c:1/61").1.as_deref(), Some("Deep Glow"));
        assert_eq!(find("c:1/66").1.as_deref(), Some("Maxon App"));
        assert_eq!(find("c:1/71"), ("c:1/71".into(), Some("Boris FX Sapphire".into()), Some("2025 AE".into())));
        assert_eq!(find("c:1/72").2.as_deref(), Some("2025 OFX"));
        // Активатор из альбома исключён, отдельной единицы у него нет
        assert!(!view.iter().any(|v| v.0 == "c:1/69"), "{view:#?}");
        let rg = u.iter().find(|x| x.key == "c:1/67").unwrap();
        assert!(rg.excluded.iter().any(|e| e.name.contains("Unlocker")), "{:?}", rg.excluded);
        // Части одной сборки без версий не делятся
        let pack = u.iter().find(|x| x.key == "c:1/80").unwrap();
        assert_eq!(pack.files.len(), 2);
        assert!(!pack.split);
    }

    #[test]
    fn activators_and_license_files_are_blocked() {
        let m = vec![
            msg(60, None, "АКТИВАТОР ДЛЯ RedGiant", Some(("RedGiant Activation Service Unlocker.exe", 5))),
            msg(75, None, "Выберите эффект Optical Flares…", Some(("ElementLicense.license", 1))),
            msg(76, None, "Setup", Some(("Readme.pdf.exe", 1))),
        ];
        let u = units(&m, "c:1");
        assert_eq!(u.len(), 3);
        assert!(u.iter().all(|x| x.blocked.is_some() && x.files.is_empty()), "{u:#?}");
        assert!(u[2].blocked.as_deref().unwrap().contains("Опасные"));
    }

    #[test]
    fn junk_and_volumes() {
        assert!(is_junk("ц") && is_junk("w") && is_junk(" #tag #другой ") && !is_junk("#borisfx репак от team v.r."));
        assert!(continuation_volume("A.part2.rar") && continuation_volume("A.r00") && !continuation_volume("A.part1.rar") && !continuation_volume("A.rar"));
    }
}
