//! Historical ticket storage, retained for offline recovery of existing support.db.
//! No runtime handlers, maintenance tasks, migrations or retention cleanup are started.
pub mod store;
