//! pushes to real bare repositories, covering the checks which decide whether a commit may leave

use std::{path::Path, process::Command};

use anyhow::Result;
use assert_matches::assert_matches;
use jj_lib::{
    backend::CommitId, object_id::ObjectId as _, op_store::RefTarget, ref_name::RefName,
    repo::Repo as _,
};
use tempfile::{TempDir, tempdir};

use crate::{
    messages::{
        StoreRef,
        mutations::{GitPush, GitRefspec, MutationResult},
    },
    worker::{Mutation as _, WorkerSession, WorkspaceSession},
};

const USER: &str = "user.name = \"Test User\"\nuser.email = \"test@example.com\"";
const PRIVATE: &str = "git.private-commits = \"description('private*')\"";

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").current_dir(dir).args(args).output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// a colocated workspace in `work`, with bare repositories as its remotes
async fn mkremotes(remotes: &[&str]) -> Result<TempDir> {
    let dir = tempdir()?;
    let work = dir.path().join("work");
    std::fs::create_dir(&work)?;
    WorkerSession::default()
        .init_repository(&work, true)
        .await?;
    for remote in remotes {
        git(dir.path(), &["init", "--bare", remote])?;
        let url = dir.path().join(remote);
        git(&work, &["remote", "add", remote, url.to_str().unwrap()])?;
    }
    Ok(dir)
}

/// creates a commit with a bookmark pointing to it
async fn commit(
    ws: &mut WorkspaceSession<'_>,
    parent: Option<&CommitId>,
    description: &str,
    bookmark: &str,
) -> Result<CommitId> {
    let mut tx = ws.start_transaction().await?;
    let store = tx.repo().store().clone();
    let parent = parent.unwrap_or(store.root_commit_id()).clone();
    let tree = store.get_commit(&parent)?.tree();
    let commit = tx
        .repo_mut()
        .new_commit(vec![parent], tree)
        .set_description(description)
        .write()
        .await?;
    tx.repo_mut().set_local_bookmark_target(
        RefName::new(bookmark),
        RefTarget::normal(commit.id().clone()),
    );
    ws.finish_transaction(tx, "commit").await?;
    Ok(commit.id().clone())
}

fn bookmark_ref(name: &str) -> StoreRef {
    StoreRef::LocalBookmark {
        bookmark_name: name.to_owned(),
        has_conflict: false,
        is_synced: false,
        tracking_remotes: vec![],
        available_remotes: 0,
        potential_remotes: 0,
    }
}

async fn push(ws: &mut WorkspaceSession<'_>, refspec: GitRefspec) -> Result<MutationResult> {
    GitPush {
        refspec,
        input: None,
    }
    .execute_unboxed(ws)
    .await
}

fn to_remote(remote: &str, bookmark: &str) -> GitRefspec {
    GitRefspec::RemoteBookmark {
        remote_name: remote.to_owned(),
        bookmark_ref: bookmark_ref(bookmark),
    }
}

fn assert_private(result: MutationResult) {
    assert_matches!(result, MutationResult::PreconditionError { message }
        if message.contains("it is private (git.private-commits: 'description('private*')')"));
}

fn remote_target(dir: &TempDir, remote: &str, bookmark: &str) -> Result<String> {
    git(&dir.path().join(remote), &["rev-parse", bookmark])
}

#[tokio::test]
async fn push_rejects_private_commits() -> Result<()> {
    let dir = mkremotes(&["origin"]).await?;
    let mut session = WorkerSession::default();
    let mut ws = session.load_workspace(&dir.path().join("work")).await?;
    ws.override_config(USER).await?;

    let public = commit(&mut ws, None, "public", "main").await?;
    let result = push(&mut ws, to_remote("origin", "main")).await?;
    assert_matches!(result, MutationResult::Updated { .. });

    // the private commit is an ancestor of the bookmark, rather than its target
    let private = commit(&mut ws, Some(&public), "private", "main").await?;
    let tip = commit(&mut ws, Some(&private), "tip", "main").await?;
    ws.override_config(PRIVATE).await?;

    assert_private(push(&mut ws, to_remote("origin", "main")).await?);
    let all_remotes = GitRefspec::AllRemotes {
        bookmark_ref: bookmark_ref("main"),
    };
    assert_private(push(&mut ws, all_remotes).await?);
    let all_bookmarks = GitRefspec::AllBookmarks {
        remote_name: "origin".to_owned(),
    };
    assert_private(push(&mut ws, all_bookmarks).await?);
    assert_eq!(remote_target(&dir, "origin", "main")?, public.hex());

    // the same push is only prevented by the setting
    ws.override_config("git.private-commits = \"none()\"")
        .await?;
    let result = push(&mut ws, to_remote("origin", "main")).await?;
    assert_matches!(result, MutationResult::Updated { .. });
    assert_eq!(remote_target(&dir, "origin", "main")?, tip.hex());

    Ok(())
}

#[tokio::test]
async fn push_allows_private_commits_already_on_remote() -> Result<()> {
    let dir = mkremotes(&["origin"]).await?;
    let mut session = WorkerSession::default();
    let mut ws = session.load_workspace(&dir.path().join("work")).await?;
    ws.override_config(USER).await?;

    let private = commit(&mut ws, None, "private", "main").await?;
    push(&mut ws, to_remote("origin", "main")).await?;
    ws.override_config(PRIVATE).await?;

    // a new bookmark has no remote ref of its own to compare with
    let feature = commit(&mut ws, Some(&private), "feature", "feature").await?;
    let result = push(&mut ws, to_remote("origin", "feature")).await?;
    assert_matches!(result, MutationResult::Updated { .. });
    assert_eq!(remote_target(&dir, "origin", "feature")?, feature.hex());

    Ok(())
}

#[tokio::test]
async fn push_checks_each_remote_separately() -> Result<()> {
    let dir = mkremotes(&["origin", "public"]).await?;
    let mut session = WorkerSession::default();
    let mut ws = session.load_workspace(&dir.path().join("work")).await?;
    ws.override_config(USER).await?;

    let base = commit(&mut ws, None, "base", "main").await?;
    push(&mut ws, to_remote("origin", "main")).await?;
    push(&mut ws, to_remote("public", "main")).await?;

    // already on origin, but still new to the other remote
    commit(&mut ws, Some(&base), "private", "main").await?;
    push(&mut ws, to_remote("origin", "main")).await?;
    ws.override_config(PRIVATE).await?;

    let all_remotes = GitRefspec::AllRemotes {
        bookmark_ref: bookmark_ref("main"),
    };
    assert_private(push(&mut ws, all_remotes).await?);
    assert_eq!(remote_target(&dir, "public", "main")?, base.hex());

    Ok(())
}
