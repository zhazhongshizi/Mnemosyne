use std::{fs, path::Path};

use mnemosyne_platform::workspace::canonical_workspace;
use mnemosyne_protocol::identity::WorkspaceLocation;
use mnemosyne_storage::{
    DAEMON_BOOTSTRAP_MIGRATIONS, IsolatedTempDir, StorageConfig, StorageError, StorageWorker,
    identity::WorkspaceBinding,
};

fn binding(path: &Path) -> WorkspaceBinding {
    let native = canonical_workspace(&WorkspaceLocation {
        path: path.to_str().unwrap().to_owned(),
        wsl: None,
    })
    .unwrap();
    WorkspaceBinding {
        canonical_path: native.path,
        object_key: native.object_key,
        environment: native.environment,
    }
}

#[tokio::test]
async fn moved_native_workspace_needs_explicit_rebind() {
    let temp = IsolatedTempDir::new("workspace-normal-relocation").unwrap();
    let old_path = temp.path().join("old-dir");
    let new_path = temp.path().join("new-dir");
    fs::create_dir(&old_path).unwrap();
    let first = binding(&old_path);
    let old_identity = first.object_key.clone();
    let config = StorageConfig::new(temp.path().join("daemon.db"));
    let (worker, _) = StorageWorker::open(config).unwrap();
    let s = worker.handle();
    s.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
    let admin = s.initialize_admin_principal().await.unwrap();
    let a = s
        .create_project(admin, "synthetic A".to_owned())
        .await
        .unwrap()
        .project_id;
    let b = s
        .create_project(admin, "synthetic B".to_owned())
        .await
        .unwrap()
        .project_id;
    let existing = s.register_workspace(admin, a, first).await.unwrap();

    fs::rename(&old_path, &new_path).unwrap();
    let moved = binding(&new_path);
    assert_eq!(moved.object_key, old_identity);
    assert_ne!(moved.canonical_path, existing.canonical_path);
    assert!(matches!(
        s.lookup_workspace(binding(&new_path)).await,
        Err(StorageError::Conflict(ref detail)) if detail.contains("unbind the old registration")
    ));
    assert!(matches!(
        s.register_workspace(admin, a, binding(&new_path)).await,
        Err(StorageError::Conflict(ref detail)) if detail.contains("unbind the old registration")
    ));
    assert!(matches!(
        s.register_workspace(admin, b, binding(&new_path)).await,
        Err(StorageError::Conflict(ref detail)) if detail.contains("another project")
    ));
    s.unbind_workspace(admin, existing.workspace_id)
        .await
        .unwrap();
    let rebound = s
        .register_workspace(admin, a, binding(&new_path))
        .await
        .unwrap();
    assert_ne!(rebound.workspace_id, existing.workspace_id);
    assert_eq!(rebound.canonical_path, moved.canonical_path);
    assert_eq!(
        s.lookup_workspace(binding(&new_path))
            .await
            .unwrap()
            .project_id,
        a
    );
    worker.shutdown().await.unwrap();
}
