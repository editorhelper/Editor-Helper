use chrono::Duration;
use eh_server::auth::{
    identity::IdentityStore,
    models::{LoginResult, TelegramAuthOutcome},
};

fn login(store: &IdentityStore, telegram: i64, device: &str, owner: Option<&str>) -> LoginResult {
    let challenge = store.start_telegram_auth(Duration::minutes(5), device, Some("fixture"), None).unwrap();
    if let Some(owner) = owner {
        assert!(store.sponsor_challenge(&challenge.request_id, device, owner).unwrap());
    }
    store.begin_telegram_confirmation(&challenge.request_id, telegram, None, Some("fixture"), None).unwrap();
    store.confirm_telegram_login(&challenge.request_id, telegram).unwrap();
    match store.complete_telegram_auth(&challenge.request_id, Some(100), Some(device), Some("fixture")).unwrap() {
        TelegramAuthOutcome::Session(result) => result,
        _ => panic!("fixture login failed"),
    }
}

#[test]
fn normal_login_replaces_only_same_installation_and_cannot_forge_owner() {
    let root = tempfile::tempdir().unwrap();
    let store = IdentityStore::open(root.path(), 8, Some(100), false).unwrap();
    let a = login(&store, 1, "installation-a", None);
    let different = login(&store, 2, "installation-b", None);
    let challenge = store.start_telegram_auth(Duration::minutes(5), "installation-a", None, None).unwrap();
    assert!(!store.sponsor_challenge(&challenge.request_id, "installation-a", &a.token).unwrap());
    assert!(!store.sponsor_challenge(&challenge.request_id, "installation-a", "forged-owner").unwrap());
    assert!(store.authenticate(&a.token).unwrap().is_some(), "start must not revoke anything");
    let b = login(&store, 3, "installation-a", None);
    assert!(store.authenticate(&a.token).unwrap().is_none());
    assert!(store.authenticate(&b.token).unwrap().is_some());
    assert!(store.authenticate(&different.token).unwrap().is_some());
    assert!(!store.can_use_several_accounts(&b.token).unwrap());
}

#[test]
fn owner_sponsors_real_logins_and_revocation_disables_group() {
    let root = tempfile::tempdir().unwrap();
    let store = IdentityStore::open(root.path(), 8, Some(100), false).unwrap();
    let owner = login(&store, 100, "installation", None);
    let member = login(&store, 1, "installation", Some(&owner.token));
    assert!(store.authenticate(&owner.token).unwrap().is_some());
    assert!(store.authenticate(&member.token).unwrap().is_some());
    assert!(store.can_use_several_accounts(&member.token).unwrap());
    let c = store.start_telegram_auth(Duration::minutes(5), "different-installation", None, None).unwrap();
    assert!(!store.sponsor_challenge(&c.request_id, "different-installation", &owner.token).unwrap());
    store.revoke_session(&owner.token).unwrap();
    assert!(store.authenticate(&member.token).unwrap().is_none());
    assert!(!store.can_use_several_accounts(&member.token).unwrap());
    let owner_again = login(&store, 100, "installation", None);
    assert!(store.authenticate(&owner_again.token).unwrap().is_some());
    assert!(store.authenticate(&member.token).unwrap().is_none(), "Owner re-login must not revive revoked member tokens");
    // Unprivileged re-login cannot revive the revoked group.
    let fresh = login(&store, 1, "installation", None);
    assert!(store.authenticate(&fresh.token).unwrap().is_some());
    assert!(!store.can_use_several_accounts(&fresh.token).unwrap());
}

#[test]
fn reopen_preserves_scopes_and_demoting_owner_removes_privilege() {
    let root = tempfile::tempdir().unwrap();
    let store = IdentityStore::open(root.path(), 8, Some(100), false).unwrap();
    let owner = login(&store, 100, "installation", None);
    let member = login(&store, 1, "installation", Some(&owner.token));
    drop(store);
    let store = IdentityStore::open(root.path(), 8, Some(100), false).unwrap();
    assert!(store.authenticate(&member.token).unwrap().is_some());
    // Test-only database, no live account is modified.
    let c = rusqlite::Connection::open(root.path().join("identity.db")).unwrap();
    c.execute("UPDATE users SET role='User' WHERE id=?1", [owner.user.id]).unwrap();
    assert!(store.authenticate(&member.token).unwrap().is_none());
    assert!(!store.mutate_favorite_checked(&member.token, "fixture-after-demotion", true).unwrap());
}
