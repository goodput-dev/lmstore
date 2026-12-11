use super::*;
use chrono::Duration;

fn store() -> AuthStore {
    AuthStore::temporary().unwrap()
}

#[test]
fn users_sign_in_with_their_password() {
    let s = store();
    let u = s
        .create_user("Ada@Example.com", "Ada", "correct horse", false)
        .unwrap();
    assert_eq!(u.email, "ada@example.com");
    assert!(u.password_hash.starts_with("$argon2id$"));
    assert!(s
        .verify_password("ada@example.com", "correct horse")
        .unwrap()
        .is_some());
    assert!(s
        .verify_password("ADA@example.com", "correct horse")
        .unwrap()
        .is_some());
    assert!(s
        .verify_password("ada@example.com", "wrong")
        .unwrap()
        .is_none());
    assert!(s
        .verify_password("nobody@example.com", "correct horse")
        .unwrap()
        .is_none());
    // Public view drops the hash
    assert!(serde_json::to_string(&u.public())
        .unwrap()
        .find("argon2")
        .is_none());
}

#[test]
fn duplicate_and_invalid_users_are_rejected() {
    let s = store();
    s.create_user("a@b.co", "", "password1", false).unwrap();
    assert!(matches!(
        s.create_user("A@B.co", "", "password1", false),
        Err(AuthError::Conflict(_))
    ));
    assert!(matches!(
        s.create_user("not-an-email", "", "password1", false),
        Err(AuthError::Invalid(_))
    ));
    assert!(matches!(
        s.create_user("c@d.co", "", "short", false),
        Err(AuthError::Invalid(_))
    ));
    assert_eq!(s.user_count(), 1);
}

#[test]
fn sessions_expire_and_end_on_password_change() {
    let s = store();
    let u = s.create_user("a@b.co", "", "password1", false).unwrap();
    let (token, _) = s.create_session(&u.id, Duration::hours(1)).unwrap();
    assert!(token.starts_with("lms_session_"));
    assert_eq!(s.session_user(&token).unwrap().unwrap().id, u.id);
    assert!(s.session_user("lms_session_bogus").unwrap().is_none());

    let (expired, _) = s.create_session(&u.id, Duration::seconds(-1)).unwrap();
    assert!(s.session_user(&expired).unwrap().is_none());

    s.set_password(&u.id, "password2").unwrap();
    assert!(s.session_user(&token).unwrap().is_none());
    assert!(s.verify_password("a@b.co", "password2").unwrap().is_some());

    let (t2, _) = s.create_session(&u.id, Duration::hours(1)).unwrap();
    s.delete_session(&t2).unwrap();
    assert!(s.session_user(&t2).unwrap().is_none());
}

#[test]
fn roles_follow_org_membership() {
    let s = store();
    let owner = s.create_user("o@x.co", "", "password1", false).unwrap();
    let viewer = s.create_user("v@x.co", "", "password1", false).unwrap();
    let outsider = s.create_user("z@x.co", "", "password1", false).unwrap();
    let admin = s.create_user("root@x.co", "", "password1", true).unwrap();
    let org = s.create_org("acme", "Acme", Some(&owner.id)).unwrap();
    s.set_member(&org.id, &viewer.id, Role::Viewer).unwrap();
    let p = s.create_project(&org.id, "checkout", "").unwrap();

    assert_eq!(s.project_role(&owner, &p).unwrap(), Some(Role::Owner));
    assert_eq!(s.project_role(&viewer, &p).unwrap(), Some(Role::Viewer));
    assert_eq!(s.project_role(&outsider, &p).unwrap(), None);
    assert_eq!(s.project_role(&admin, &p).unwrap(), Some(Role::Owner));
    assert_eq!(s.projects_for_user(&viewer).unwrap().len(), 1);
    assert!(s.projects_for_user(&outsider).unwrap().is_empty());

    // The last owner cannot leave
    assert!(s.remove_member(&org.id, &owner.id).is_err());
    s.remove_member(&org.id, &viewer.id).unwrap();
    assert_eq!(s.project_role(&viewer, &p).unwrap(), None);

    // Slugs are unique and validated
    assert!(matches!(
        s.create_project(&org.id, "checkout", ""),
        Err(AuthError::Conflict(_))
    ));
    assert!(s.create_project(&org.id, "Bad Name", "").is_err());
    assert!(matches!(
        s.create_org("acme", "", None),
        Err(AuthError::Conflict(_))
    ));
    assert!(Role::Owner > Role::Admin && Role::Admin > Role::Member && Role::Member > Role::Viewer);
}

#[test]
fn keys_resolve_to_their_project_until_revoked() {
    let s = store();
    let org = s.create_org("acme", "", None).unwrap();
    let p = s.create_project(&org.id, "checkout", "").unwrap();
    let (ingest, rec) = s
        .create_key(&p.id, KeyKind::Ingest, "claude code", None)
        .unwrap();
    assert!(ingest.starts_with("lms_ingest_"));
    assert!(rec.key_hash.starts_with("sha256:"));
    assert!(!serde_json::to_string(&rec).unwrap().contains(&ingest));
    let (key, project) = s.lookup_key(&ingest).unwrap().unwrap();
    assert_eq!(project.slug, "checkout");
    assert!(key.kind.can_ingest() && !key.kind.can_query());

    let (api, _) = s
        .create_key(&p.id, KeyKind::Api { role: Role::Viewer }, "ci", None)
        .unwrap();
    assert!(api.starts_with("lms_key_"));
    let (k, _) = s.lookup_key(&api).unwrap().unwrap();
    assert!(k.kind.can_query() && !k.kind.can_ingest());
    assert!(s
        .create_key(&p.id, KeyKind::Api { role: Role::Owner }, "", None)
        .is_err());

    s.revoke_key(&rec.id).unwrap();
    assert!(s.lookup_key(&ingest).unwrap().is_none());
    assert!(s.lookup_key("lms_ingest_nope").unwrap().is_none());
    assert_eq!(s.keys_for_project(&p.id).unwrap().len(), 2);

    s.delete_project(&p.id).unwrap();
    assert!(s.lookup_key(&api).unwrap().is_none());
    assert!(s.project_by_slug("checkout").unwrap().is_none());
}

#[test]
fn quotas_limit_daily_usage() {
    let s = store();
    let org = s.create_org("acme", "", None).unwrap();
    let p = s.create_project(&org.id, "p1", "").unwrap();
    // Unlimited by default
    for _ in 0..5 {
        s.consume(&p.id, UsageKind::Queries).unwrap();
    }
    s.set_quota(
        &p.id,
        &Quota {
            queries_per_day: Some(6),
            ingest_requests_per_day: None,
        },
    )
    .unwrap();
    assert_eq!(s.consume(&p.id, UsageKind::Queries).unwrap(), 6);
    let err = s.consume(&p.id, UsageKind::Queries).unwrap_err();
    assert!(
        matches!(
            err,
            AuthError::QuotaExceeded {
                limit: 6,
                current: 6,
                ..
            }
        ),
        "{err}"
    );
    s.consume(&p.id, UsageKind::IngestRequests).unwrap();
    let usage = s.usage(&p.id, 2).unwrap();
    assert_eq!(usage.len(), 2);
    assert_eq!(usage[0].queries, 6);
    assert_eq!(usage[0].ingest_requests, 1);
    assert_eq!(usage[1].queries, 0);
}

#[test]
fn ensure_admin_bootstraps_once() {
    let s = store();
    let (u, created) = s.ensure_admin("root@example.com", "password1").unwrap();
    assert!(created && u.server_admin);
    assert!(s.project_by_slug("default").unwrap().is_some());
    let (_, created) = s
        .ensure_admin("root@example.com", "other-password")
        .unwrap();
    assert!(!created);
    assert!(s
        .verify_password("root@example.com", "password1")
        .unwrap()
        .is_some());
}

#[test]
fn store_persists_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = AuthStore::open(dir.path().join("auth")).unwrap();
        s.ensure_admin("root@example.com", "password1").unwrap();
        s.flush().unwrap();
    }
    let s = AuthStore::open(dir.path().join("auth")).unwrap();
    assert!(s
        .verify_password("root@example.com", "password1")
        .unwrap()
        .is_some());
}

#[test]
fn device_flow_is_a_documented_stub() {
    use device::DeviceAuthProvider;
    let flow = device::GoodputDeviceFlow;
    assert_eq!(flow.name(), "goodput");
    assert!(matches!(flow.start(), Err(AuthError::NotSupported(_))));
}
