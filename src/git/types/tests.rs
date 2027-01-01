use super::*;

#[test]
fn has_both_requires_staged_and_unstaged() {
    let staged_only = FileStatus {
        path: PathBuf::from("a.txt"),
        staged: Some(Change {
            kind: EntryKind::New,
            old_path: None,
        }),
        unstaged: None,
        conflict: false,
    };
    assert!(!staged_only.has_both());

    let both = FileStatus {
        path: PathBuf::from("b.txt"),
        staged: Some(Change {
            kind: EntryKind::Modified,
            old_path: None,
        }),
        unstaged: Some(Change {
            kind: EntryKind::Deleted,
            old_path: None,
        }),
        conflict: false,
    };
    assert!(both.has_both());
}

#[test]
fn snapshot_constructs_with_head_and_entries() {
    let snapshot = Snapshot::new(
        HeadState::Normal {
            branch: "main".into(),
            oid: "abc123".into(),
            ahead: Some(1),
            behind: None,
        },
        vec![
            FileStatus {
                path: PathBuf::from("src/main.rs"),
                staged: None,
                unstaged: Some(Change {
                    kind: EntryKind::Modified,
                    old_path: None,
                }),
                conflict: false,
            },
            FileStatus {
                path: PathBuf::from("conflict.txt"),
                staged: None,
                unstaged: None,
                conflict: true,
            },
        ],
    );

    assert_eq!(snapshot.entries.len(), 2);
    assert_eq!(snapshot.entries[0].path, PathBuf::from("src/main.rs"));
    assert_eq!(
        snapshot.conflicts,
        vec![ConflictEntry {
            path: PathBuf::from("conflict.txt"),
        }]
    );
    assert_eq!(snapshot.op_state, RepoOpState::None);
    let status = snapshot.status();
    assert_eq!(status.head, snapshot.head);
    assert_eq!(status.conflicts, snapshot.conflicts);
    assert!(matches!(
        snapshot.head,
        HeadState::Normal {
            ahead: Some(1),
            behind: None,
            ..
        }
    ));
}

#[test]
fn default_options_are_off() {
    let options = PushOptions::default();
    assert!(!options.force_with_lease);
    assert!(!options.set_upstream);

    let capabilities = Capabilities::default();
    assert_eq!(capabilities.git_cli_version, None);
    assert!(!capabilities.hooks_supported);
}
