//! Сравнение версий по SemVer 2.0: `[v]MAJOR[.MINOR[.PATCH]][-prerelease][+build]`.
//!
//! Числовые идентификаторы предрелиза сравниваются как числа (beta.10 новее beta.9).
//! Числовой идентификатор младше буквенного. При равном префиксе более короткий набор
//! младше. Метаданные сборки (+hash) при сравнении игнорируются.

use std::cmp::Ordering;
use std::fmt;

/// Равенство — по порядку версий, как в C#: beta.007 и beta.7 одна версия.
#[derive(Debug, Clone)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// Предрелизная часть без дефиса ("beta.2"); None у стабильной версии.
    pub pre_release: Option<String>,
}

impl SemVer {
    pub fn parse(text: &str) -> Option<SemVer> {
        let mut value = text.trim();
        if value.is_empty() {
            return None;
        }
        if value.starts_with('v') || value.starts_with('V') {
            value = &value[1..];
        }
        if let Some(plus) = value.find('+') {
            value = &value[..plus];
        }
        let mut pre = None;
        if let Some(dash) = value.find('-') {
            let p = &value[dash + 1..];
            if !is_valid_pre_release(p) {
                return None;
            }
            pre = Some(p.to_string());
            value = &value[..dash];
        }
        let parts: Vec<&str> = value.split('.').collect();
        if parts.is_empty() || parts.len() > 3 {
            return None;
        }
        let mut numbers = [0u64; 3];
        for (i, part) in parts.iter().enumerate() {
            if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            numbers[i] = part.parse().ok()?;
        }
        Some(SemVer { major: numbers[0], minor: numbers[1], patch: numbers[2], pre_release: pre })
    }

    pub fn is_pre_release(&self) -> bool {
        self.pre_release.is_some()
    }

    /// Сравнение строк-версий. Нераспознанная версия младше любой распознанной, две
    /// нераспознанные равны: мусорный тег никогда не станет «последним» релизом.
    pub fn compare_str(left: Option<&str>, right: Option<&str>) -> Ordering {
        let l = left.and_then(SemVer::parse);
        let r = right.and_then(SemVer::parse);
        match (l, r) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Less,
            (Some(_), None) => Ordering::Greater,
            (Some(l), Some(r)) => l.cmp(&r),
        }
    }

    pub fn is_newer(candidate: &str, current: &str) -> bool {
        match (SemVer::parse(candidate), SemVer::parse(current)) {
            (Some(c), Some(cur)) => c > cur,
            _ => false,
        }
    }

    /// Сравнение предрелизных частей по правилам SemVer 2.0, п. 11.
    pub fn compare_pre_release(left: Option<&str>, right: Option<&str>) -> Ordering {
        let (a, b) = match (left, right) {
            (None, None) => return Ordering::Equal,
            // Стабильная версия новее любого предрелиза с тем же номером
            (None, Some(_)) => return Ordering::Greater,
            (Some(_), None) => return Ordering::Less,
            (Some(a), Some(b)) => (a, b),
        };
        let a: Vec<&str> = a.split('.').collect();
        let b: Vec<&str> = b.split('.').collect();
        for (x, y) in a.iter().zip(b.iter()) {
            let xn = x.bytes().all(|c| c.is_ascii_digit());
            let yn = y.bytes().all(|c| c.is_ascii_digit());
            let cmp = if xn && yn {
                // Числа произвольной длины: сначала длина без ведущих нулей, потом строка
                let xs = x.trim_start_matches('0');
                let ys = y.trim_start_matches('0');
                xs.len().cmp(&ys.len()).then_with(|| xs.cmp(ys))
            } else if xn {
                Ordering::Less
            } else if yn {
                Ordering::Greater
            } else {
                x.cmp(y)
            };
            if cmp != Ordering::Equal {
                return cmp;
            }
        }
        a.len().cmp(&b.len())
    }
}

fn is_valid_pre_release(pre: &str) -> bool {
    !pre.is_empty() && pre.split('.').all(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'))
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then(self.minor.cmp(&other.minor))
            .then(self.patch.cmp(&other.patch))
            .then_with(|| SemVer::compare_pre_release(self.pre_release.as_deref(), other.pre_release.as_deref()))
    }
}

impl PartialEq for SemVer {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for SemVer {}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre_release {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> SemVer {
        SemVer::parse(s).unwrap_or_else(|| panic!("не разобралось: {s}"))
    }

    #[test]
    fn parses_short_and_prefixed_forms() {
        assert_eq!(p("v1").to_string(), "1.0.0");
        assert_eq!(p("1.2").to_string(), "1.2.0");
        assert_eq!(p(" V0.5.4-beta.6+abc ").to_string(), "0.5.4-beta.6");
        assert!(p("0.0.2-beta").is_pre_release());
    }

    #[test]
    fn rejects_garbage() {
        for bad in ["", " ", "v", "1.2.3.4", "1..2", "1.2.x", "1.2.3-", "1.2.3-a..b", "1.2.3-а", "1234567890.0.0"] {
            assert!(SemVer::parse(bad).is_none(), "{bad:?} должно отклоняться");
        }
    }

    #[test]
    fn orders_like_semver_spec() {
        let chain = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "1.0.1",
            "1.1.0",
            "2.0.0",
        ];
        for w in chain.windows(2) {
            assert!(p(w[0]) < p(w[1]), "{} < {}", w[0], w[1]);
        }
        assert!(p("0.5.4-beta.10") > p("0.5.4-beta.9"));
        assert_eq!(p("1.0.0+a").cmp(&p("1.0.0+b")), Ordering::Equal);
        assert_eq!(p("1.0.0-beta.007"), p("1.0.0-beta.7"));
    }

    #[test]
    fn string_compare_treats_garbage_as_oldest() {
        assert_eq!(SemVer::compare_str(Some("junk"), Some("0.0.1")), Ordering::Less);
        assert_eq!(SemVer::compare_str(Some("junk"), Some("other")), Ordering::Equal);
        assert_eq!(SemVer::compare_str(None, None), Ordering::Equal);
        assert!(SemVer::is_newer("v0.10.0", "0.9.9"));
        assert!(!SemVer::is_newer("junk", "0.0.1"));
        assert!(!SemVer::is_newer("0.0.1", "junk"));
    }
}
