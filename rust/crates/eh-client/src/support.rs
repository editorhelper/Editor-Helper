//! Direct support contact; diagnostics are exported locally by the log console.
pub use eh_shared::links::SUPPORT_URL;
pub fn is_support_link(value: &str) -> bool {
    value == SUPPORT_URL
}
#[cfg(test)]
mod tests {
    #[test]
    fn only_the_official_support_contact() {
        assert!(super::is_support_link(super::SUPPORT_URL));
        assert!(!super::is_support_link("https://t.me/other_account"));
        assert!(!super::is_support_link("https://t.me/editorhelper_support?start=ticket"));
    }
}
