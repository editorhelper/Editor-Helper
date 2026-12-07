//! Общий код Editor Helper. Его используют сервер, клиент, установщик и утилита подписи,
//! поэтому правила сравнения версий, формат подписи и разбор файлов поста у всех одинаковые.
//! Поведение повторяет C#-исходники из `Shared/` один в один: старый и новый код
//! должны давать одинаковый результат на одних и тех же данных.

pub mod build_info;
pub mod diagnostics;
pub mod install_recipe;
pub mod lang;
pub mod links;
pub mod package_plan;
pub mod pe_meta;
pub mod release_notes;
pub mod semver;
pub mod update_job;
pub mod update_policy;
pub mod update_signature;

pub use package_plan::{ArchiveSet, PackagePlan, PackageScenario};
pub use semver::SemVer;
