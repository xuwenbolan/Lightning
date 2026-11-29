//! Share policies are checked where shares are created (BC-29).

use super::*;
use crate::error::ErrorCode;
use chrono::Duration;
use lightning_proto::{ArchiveEncryption, ShareMode, SharePolicy};
use tempfile::tempdir;

fn code_and_field(err: &anyhow::Error) -> (ErrorCode, Option<String>) {
    let app = AppError::from(err);
    (app.code, app.field)
}

#[tokio::test]
async fn a_share_that_could_never_be_downloaded_is_not_created() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let file = dir.path().join("a.txt");
    std::fs::write(&file, b"hello").unwrap();

    for (field, policy) in [
        (
            "policy.max_downloads",
            SharePolicy {
                max_downloads: Some(0),
                ..Default::default()
            },
        ),
        (
            "policy.expires_at",
            SharePolicy {
                expires_at: Some(Utc::now() - Duration::hours(1)),
                ..Default::default()
            },
        ),
    ] {
        let err = svc
            .create_p2p_share(vec![file.clone()], ShareMode::P2pSeeding, policy)
            .await
            .unwrap_err();
        assert_eq!(
            code_and_field(&err),
            (ErrorCode::InvalidInput, Some(field.to_string()))
        );
    }

    // The OpenList path checks what it keeps of the policy (its expiry), before it needs
    // a server.
    let err = svc
        .create_openlist_archive(
            vec![file.clone()],
            ArchiveEncryption::E2ee,
            SharePolicy {
                expires_at: Some(Utc::now()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        code_and_field(&err),
        (ErrorCode::InvalidInput, Some("policy.expires_at".into()))
    );

    assert!(svc.list_shares().unwrap().is_empty());
    svc.shutdown().await;
}
