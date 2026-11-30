//! Direct support contact; diagnostics are exported locally by the log console.
pub use eh_shared::links::SUPPORT_URL;
pub fn is_support_link(value: &str) -> bool {
    value == SUPPORT_URL
}
