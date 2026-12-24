mod change;
mod r#ref;
mod revision;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Error, Result, anyhow};
use async_trait::async_trait;
use futures_util::{AsyncReadExt, TryStreamExt};
use itertools::Itertools;
use jj_cli::{
    cli_util::short_operation_hash,
    git_util::load_git_import_options,
    merge_tools::{self, ConflictResolveError, ExternalMergeTool, MergeEditor},
    revset_util,
    ui::Ui,
};
use jj_lib::{
    backend::{CommitId, TreeValue},
    conflicts::{self, ConflictMaterializeOptions, MaterializedTreeValue},
    git::{
        self, GitFetchRefExpression, GitPushOptions, GitPushRefTargets, GitSettings,
        GitSubprocessOptions, REMOTE_NAME_FOR_LOCAL_GIT_REPO,
    },
    merge::Diff,
    merged_tree::MergedTree,
    object_id::ObjectId as ObjectIdTrait,
    op_store,
    operation::Operation,
    ref_name::WorkspaceNameBuf,
    ref_name::{GitRefNameBuf, RefNameBuf, RemoteName, RemoteNameBuf, RemoteRefSymbol},
    refs::{self, LocalAndRemoteRef, RefPushAction},
    repo::Repo,
    repo_path::RepoPath,
    revset::{self, RevsetStreamExt},
    rewrite::{self},
    store::Store,
    str_util::StringExpression,
    transaction::Transaction,
};

use super::{
    Mutation,
    git_util::{AuthContext, get_git_remote_names},
    gui_util::{REDO_OP_DESC_PREFIX, UNDO_OP_DESC_PREFIX, WorkspaceSession, restored_operation},
};

use crate::messages::mutations::{
    ExternalDiff, ExternalResolve, ForgetWorkspace, GitFetch, GitPush, GitRefspec, MutationOptions,
    MutationResult, RedoOperation, RenameWorkspace, UndoOperation,
};

macro_rules! precondition {
    ($($args:tt)*) => {
        return Ok(MutationResult::PreconditionError { message: format!($($args)*) })
    }
}

#[async_trait(?Send)]
impl Mutation for ExternalDiff {
    async fn execute(
        self: Box<Self>,
        ws: &mut WorkspaceSession,
        _options: &MutationOptions,
    ) -> Result<MutationResult> {
        let commit = ws.resolve_change_id(&self.id)?;
        let parents = commit.parents().await?;
        let from_tree = rewrite::merge_commit_trees(ws.repo(), &parents).await?;
        let to_tree = commit.tree();

        let tool_args: jj_cli::config::CommandNameAndArgs =
            ws.settings().get("ui.diff-formatter")?;
        let tool = if let Some(name) = tool_args.as_str() {
            merge_tools::get_external_tool_config(ws.settings(), name)?
                .unwrap_or_else(|| ExternalMergeTool::with_program(name))
        } else {
            ExternalMergeTool::with_diff_args(&tool_args)
        };

        let repo_path = self.path.as_repo_path()?;
        let store = ws.repo().store().clone();
        let materialize_options = ws.conflict_materialize_options();
        let left_content =
            read_file_content(&store, &from_tree, repo_path, &materialize_options).await?;
        let right_content =
            read_file_content(&store, &to_tree, repo_path, &materialize_options).await?;
        let relative_path = repo_path.to_fs_path(Path::new(""))?; // to_fs_path_unchecked would allow traversal

        std::thread::spawn(move || {
            let run = || -> Result<()> {
                let temp_dir = tempfile::Builder::new().prefix("jj-diff-").tempdir()?;

                let left_dir = temp_dir.path().join("left");
                let right_dir = temp_dir.path().join("right");
                let left_path = left_dir.join(&relative_path);
                let right_path = right_dir.join(&relative_path);

                if let Some(parent) = left_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                if let Some(parent) = right_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&left_path, &left_content)?;
                std::fs::write(&right_path, &right_content)?;

                let left_rel = left_path
                    .strip_prefix(temp_dir.path())
                    .unwrap()
                    .as_os_str()
                    .to_owned();
                let right_rel = right_path
                    .strip_prefix(temp_dir.path())
                    .unwrap()
                    .as_os_str()
                    .to_owned();
                let patterns = HashMap::from([
                    ("left", left_rel),
                    ("right", right_rel),
                    ("width", "80".into()),
                ]);

                let ui = Ui::null();
                merge_tools::invoke_external_diff(
                    &ui,
                    &mut std::io::sink(),
                    &tool,
                    temp_dir.path(),
                    &patterns,
                )?;
                Ok(())
            };
            if let Err(e) = run() {
                log::error!("external diff tool: {e:#}");
            }
        });

        Ok(MutationResult::Unchanged)
    }
}

#[async_trait(?Send)]
impl Mutation for ExternalResolve {
    async fn execute(
        self: Box<Self>,
        ws: &mut WorkspaceSession,
        _options: &MutationOptions,
    ) -> Result<MutationResult> {
        let commit = ws.resolve_change_id(&self.id)?;

        if ws.check_immutable(vec![commit.id().clone()])? {
            precondition!("Revision is immutable");
        }

        let tree = commit.tree();
        let repo_path = self.path.as_repo_path()?;

        let ui = Ui::null();
        let merge_editor = MergeEditor::from_settings(
            &ui,
            ws.settings(),
            ws.env().path_converter().clone(),
            ws.env().conflict_marker_style(),
        )
        .context("failed to load merge editor config")?;

        let (new_tree, _partial) = match merge_editor.edit_files(&ui, &tree, &[repo_path]).await {
            Ok(result) => result,
            Err(ConflictResolveError::EmptyOrUnchanged) => {
                return Ok(MutationResult::Unchanged);
            }
            Err(err) => return Err(err.into()),
        };

        if new_tree.tree_ids() == tree.tree_ids() {
            return Ok(MutationResult::Unchanged);
        }

        let mut tx = ws.start_transaction().await?;
        tx.repo_mut()
            .rewrite_commit(&commit)
            .await
            .set_tree(new_tree)
            .write()
            .await?;

        match ws
            .finish_transaction(tx, format!("resolve conflicts in {}", commit.id().hex()))
            .await?
        {
            Some(new_status) => Ok(MutationResult::Updated {
                new_status,
                new_selection: None,
            }),
            None => Ok(MutationResult::Unchanged),
        }
    }
}

#[async_trait(?Send)]
impl Mutation for GitFetch {
    async fn execute(
        self: Box<Self>,
        ws: &mut WorkspaceSession,
        _options: &MutationOptions,
    ) -> Result<MutationResult> {
        let mut tx = ws.start_transaction().await?;

        let git_repo = match ws.git_repo() {
            Some(git_repo) => git_repo,
            None => precondition!("No git backend"),
        };

        let mut remote_patterns = Vec::new();
        match &self.refspec {
            GitRefspec::AllBookmarks { remote_name } => {
                remote_patterns.push((remote_name.clone(), None));
            }
            GitRefspec::AllRemotes { bookmark_ref } => {
                let bookmark_name = bookmark_ref.as_bookmark()?;
                for remote_name in get_git_remote_names(&git_repo) {
                    remote_patterns.push((remote_name, Some(bookmark_name.to_owned())));
                }
            }
            GitRefspec::RemoteBookmark {
                remote_name,
                bookmark_ref,
            } => {
                let bookmark_name = bookmark_ref.as_bookmark()?;
                remote_patterns.push((remote_name.clone(), Some(bookmark_name.to_owned())));
            }
        }

        // accumulate input requirements
        let mut auth_ctx = AuthContext::new(self.input);
        let progress_sender = ws.sink();
        let git_settings = GitSettings::from_settings(ws.settings())?;
        let remote_settings = ws.settings().remote_settings()?;
        let import_options = load_git_import_options(&Ui::null(), &git_settings, &remote_settings)
            .map_err(|e| Error::new(e.error))?;

        for (remote_name, pattern) in &remote_patterns {
            let remote_name = RemoteName::new(remote_name);
            let (bookmark_expr, tag_expr) = match pattern {
                Some(pattern) => (
                    StringExpression::exact(pattern.clone()),
                    StringExpression::none(),
                ),
                None => (
                    StringExpression::all(),
                    revset_util::parse_remote_fetch_tags(
                        &Ui::null(),
                        &remote_settings,
                        remote_name,
                    )
                    .map_err(|e| Error::new(e.error))?
                    .unwrap_or_else(StringExpression::all),
                ),
            };
            let ref_expr = GitFetchRefExpression {
                bookmark: bookmark_expr,
                tag: tag_expr,
            };

            let sink = Some(progress_sender.clone());
            let result = auth_ctx.with_callbacks(remote_name, sink, |cb, env| {
                let mut subprocess_options = git_settings.to_subprocess_options();
                subprocess_options.environment = env;

                let mut fetcher =
                    git::GitFetch::new(tx.repo_mut(), subprocess_options, &import_options)?;

                fetcher
                    .fetch(remote_name, &ref_expr, cb, None)
                    .context("failed to fetch")?;

                pollster::block_on(fetcher.import_refs()).context("failed to import refs")?;

                Ok(())
            });

            if let Err(err) = result {
                return Ok(auth_ctx.into_result(err));
            }
        }

        match ws
            .finish_transaction(tx, "fetch from git remote(s)".to_string())
            .await?
        {
            Some(new_status) => Ok(MutationResult::Updated {
                new_status,
                new_selection: None,
            }),
            None => Ok(MutationResult::Unchanged),
        }
    }
}

#[async_trait(?Send)]
impl Mutation for GitPush {
    async fn execute(
        self: Box<Self>,
        ws: &mut WorkspaceSession,
        _options: &MutationOptions,
    ) -> Result<MutationResult> {
        let mut tx = ws.start_transaction().await?;

        // determine bookmarks to push, recording the old and new commits
        let mut remote_bookmark_updates: Vec<(&str, Vec<(RefNameBuf, Diff<Option<CommitId>>)>)> =
            Vec::new();
        match &self.refspec {
            GitRefspec::AllBookmarks { remote_name } => {
                let remote_name_ref = RemoteNameBuf::from(remote_name);
                let mut bookmark_updates = Vec::new();
                for (bookmark_name, targets) in ws.view().local_remote_bookmarks(&remote_name_ref) {
                    if !targets.remote_ref.is_tracked() {
                        continue;
                    }

                    match classify_bookmark_push(bookmark_name.as_str(), remote_name, targets) {
                        Err(message) => return Ok(MutationResult::PreconditionError { message }),
                        Ok(None) => (),
                        Ok(Some(update)) => {
                            bookmark_updates.push((bookmark_name.to_owned(), update))
                        }
                    }
                }
                remote_bookmark_updates.push((remote_name, bookmark_updates));
            }
            GitRefspec::AllRemotes { bookmark_ref } => {
                let bookmark_name = bookmark_ref.as_bookmark()?;
                let bookmark_name_ref = RefNameBuf::from(bookmark_name);

                for (remote_name, group) in ws
                    .view()
                    .all_remote_bookmarks()
                    .filter_map(|(remote_ref_symbol, remote_ref)| {
                        if remote_ref.is_tracked()
                            && remote_ref_symbol.name == bookmark_name_ref
                            && remote_ref_symbol.remote != REMOTE_NAME_FOR_LOCAL_GIT_REPO
                        {
                            Some((remote_ref_symbol.remote, remote_ref))
                        } else {
                            None
                        }
                    })
                    .chunk_by(|(remote_name, _)| *remote_name)
                    .into_iter()
                {
                    let mut bookmark_updates = Vec::new();
                    for (_, remote_ref) in group {
                        let targets = LocalAndRemoteRef {
                            local_target: ws.view().get_local_bookmark(&bookmark_name_ref),
                            remote_ref,
                        };
                        match classify_bookmark_push(bookmark_name, remote_name.as_str(), targets) {
                            Err(message) => {
                                return Ok(MutationResult::PreconditionError { message });
                            }
                            Ok(None) => (),
                            Ok(Some(update)) => {
                                bookmark_updates.push((RefNameBuf::from(bookmark_name), update))
                            }
                        }
                    }
                    remote_bookmark_updates.push((remote_name.as_str(), bookmark_updates));
                }
            }
            GitRefspec::RemoteBookmark {
                remote_name,
                bookmark_ref,
            } => {
                let bookmark_name = bookmark_ref.as_bookmark()?;
                let bookmark_name_ref = RefNameBuf::from(bookmark_name);
                let local_target = ws.view().get_local_bookmark(&bookmark_name_ref);
                let remote_name_ref = RemoteNameBuf::from(remote_name);
                let remote_ref_symbol = RemoteRefSymbol {
                    name: &bookmark_name_ref,
                    remote: &remote_name_ref,
                };
                let remote_ref = ws.view().get_remote_bookmark(remote_ref_symbol);

                match classify_bookmark_push(
                    bookmark_name,
                    remote_name,
                    LocalAndRemoteRef {
                        local_target,
                        remote_ref,
                    },
                ) {
                    Err(message) => return Ok(MutationResult::PreconditionError { message }),
                    Ok(None) => (),
                    Ok(Some(update)) => {
                        remote_bookmark_updates
                            .push((remote_name, vec![(RefNameBuf::from(bookmark_name), update)]));
                    }
                }
            }
        }

        // check each remote separately in case of jagged sync
        for (remote_name, bookmark_updates) in &remote_bookmark_updates {
            if let Some(message) =
                find_unpushable_commit(ws, RemoteName::new(remote_name), bookmark_updates).await?
            {
                return Ok(MutationResult::PreconditionError { message });
            }
        }

        // check if there are any actual updates to push
        let has_updates = remote_bookmark_updates
            .iter()
            .any(|(_, updates)| !updates.is_empty());
        if !has_updates {
            match &self.refspec {
                GitRefspec::AllBookmarks { remote_name } => {
                    precondition!(
                        "No tracked bookmarks to push to remote '{remote_name}'. Track or push a bookmark first."
                    );
                }
                GitRefspec::AllRemotes { bookmark_ref } => {
                    let bookmark_name = bookmark_ref.as_bookmark()?;
                    precondition!("Bookmark '{bookmark_name}' is not tracked at any remote.");
                }
                GitRefspec::RemoteBookmark {
                    remote_name,
                    bookmark_ref,
                } => {
                    let bookmark_name = bookmark_ref.as_bookmark()?;
                    precondition!(
                        "Bookmark '{bookmark_name}' is not tracked at remote '{remote_name}'. Track it first."
                    );
                }
            }
        }

        // accumulate input requirements
        let mut auth_ctx = AuthContext::new(self.input);
        let event_sink = ws.sink();
        let subprocess_options = GitSubprocessOptions::from_settings(ws.settings())?;

        // push to each remote
        for (remote_name, branch_updates) in remote_bookmark_updates.into_iter() {
            let remote_name = RemoteName::new(remote_name);
            let targets = GitPushRefTargets {
                bookmarks: branch_updates,
                tags: Vec::new(),
            };

            let sink = Some(event_sink.clone());
            let result = auth_ctx.with_callbacks(remote_name, sink, |cb, env| {
                let mut subprocess_options = subprocess_options.clone();
                subprocess_options.environment = env;

                git::push_refs(
                    tx.repo_mut(),
                    subprocess_options,
                    remote_name,
                    &targets,
                    cb,
                    &GitPushOptions::default(),
                )
            });

            match result {
                Err(err) => return Ok(auth_ctx.into_result(err.into())),
                Ok(stats) if !stats.all_ok() => {
                    let format_refs = |refs: &[(_, Option<String>)]| {
                        refs.iter()
                            .map(|(ref_name, reason): &(GitRefNameBuf, _)| match reason {
                                Some(msg) if msg.as_str() != "stale info" => {
                                    format!("{} (reason: {})", ref_name.as_str(), msg)
                                }
                                _ => ref_name.as_str().to_string(),
                            })
                            .join(", ")
                    };

                    let mut message = String::new();

                    if !stats.rejected.is_empty() {
                        message += &format!(
                            "The following references unexpectedly moved on the remote: {}. Try fetching first.",
                            format_refs(&stats.rejected)
                        );
                    }

                    if !stats.remote_rejected.is_empty() {
                        if !message.is_empty() {
                            message += "\n\n";
                        }
                        message += &format!(
                            "The remote rejected the following updates: {}. Check if you have permission to push.",
                            format_refs(&stats.remote_rejected)
                        );
                    }

                    return Ok(MutationResult::PreconditionError { message });
                }
                Ok(_) => (),
            }
        }

        match ws
            .finish_transaction(
                tx,
                match &self.refspec {
                    GitRefspec::AllBookmarks { remote_name } => {
                        format!("push all tracked bookmarks to git remote {}", remote_name)
                    }
                    GitRefspec::AllRemotes { bookmark_ref } => {
                        format!(
                            "push {} to all tracked git remotes",
                            bookmark_ref.as_bookmark()?
                        )
                    }
                    GitRefspec::RemoteBookmark {
                        remote_name,
                        bookmark_ref,
                    } => {
                        format!(
                            "push {} to git remote {}",
                            bookmark_ref.as_bookmark()?,
                            remote_name
                        )
                    }
                },
            )
            .await?
        {
            Some(new_status) => Ok(MutationResult::Updated {
                new_status,
                new_selection: None,
            }),
            None => Ok(MutationResult::Unchanged),
        }
    }
}

// this is another case where it would be nice if we could reuse jj-cli's error messages
#[async_trait(?Send)]
impl Mutation for UndoOperation {
    async fn execute(
        self: Box<Self>,
        ws: &mut WorkspaceSession,
        _options: &MutationOptions,
    ) -> Result<MutationResult> {
        // snapshot first, so that unsaved changes are the next thing undone
        let tx = ws.start_transaction().await?;
        let repo_loader = tx.base_repo().loader().clone();

        // undoing an undo steps further back, to before the operation it restored
        let mut target_op = tx.base_repo().operation().clone();
        if let Some(restored_op) =
            restored_operation(&repo_loader, &target_op, UNDO_OP_DESC_PREFIX).await?
        {
            target_op = restored_op;
        }

        if let Some(op_workspace_name) = other_workspace_name(ws, &target_op) {
            precondition!(
                "Refusing to undo operation {} because it was performed in workspace {}",
                short_operation_hash(target_op.id()),
                op_workspace_name.as_symbol()
            );
        }

        let mut parent_ops = target_op.parents().await?.into_iter();
        let Some(mut restore_op) = parent_ops.next() else {
            precondition!("Cannot undo repo initialization");
        };
        if parent_ops.next().is_some() {
            precondition!("Cannot undo a merge operation");
        };

        // restore what an undo restored rather than the undo itself
        if let Some(restored_op) =
            restored_operation(&repo_loader, &restore_op, UNDO_OP_DESC_PREFIX).await?
        {
            restore_op = restored_op;
        }

        finish_restore(ws, tx, &restore_op, UNDO_OP_DESC_PREFIX).await
    }
}

#[async_trait(?Send)]
impl Mutation for RedoOperation {
    async fn execute(
        self: Box<Self>,
        ws: &mut WorkspaceSession,
        _options: &MutationOptions,
    ) -> Result<MutationResult> {
        let tx = ws.start_transaction().await?;
        let repo_loader = tx.base_repo().loader().clone();

        // redoing a redo steps further forward, to the undo before the operation it restored
        let mut target_op = tx.base_repo().operation().clone();
        if let Some(restored_op) =
            restored_operation(&repo_loader, &target_op, REDO_OP_DESC_PREFIX).await?
        {
            target_op = restored_op;
        }

        if !target_op
            .metadata()
            .description
            .starts_with(UNDO_OP_DESC_PREFIX)
        {
            precondition!("Nothing to redo");
        }

        if let Some(op_workspace_name) = other_workspace_name(ws, &target_op) {
            precondition!(
                "Refusing to redo operation {} because it was performed in workspace {}",
                short_operation_hash(target_op.id()),
                op_workspace_name.as_symbol()
            );
        }

        let mut restore_op = target_op
            .parents()
            .await?
            .into_iter()
            .exactly_one()
            .map_err(|_| anyhow!("Undo operation should have a single parent"))?;

        // restore what a redo restored rather than the redo itself
        if let Some(restored_op) =
            restored_operation(&repo_loader, &restore_op, REDO_OP_DESC_PREFIX).await?
        {
            restore_op = restored_op;
        }

        finish_restore(ws, tx, &restore_op, REDO_OP_DESC_PREFIX).await
    }
}

/// the workspace an operation was performed in, if it's not this one. undoing or redoing another
/// workspace's operations is usually a mistake, so jj refuses to do it
fn other_workspace_name<'op>(
    ws: &WorkspaceSession,
    op: &'op Operation,
) -> Option<&'op WorkspaceNameBuf> {
    op.metadata()
        .workspace_name
        .as_ref()
        .filter(|op_workspace_name| *op_workspace_name != ws.name())
}

/// commits the repo view of an earlier operation, restored as `jj op restore` does by default
async fn finish_restore(
    ws: &mut WorkspaceSession<'_>,
    mut tx: Transaction,
    restore_op: &Operation,
    description_prefix: &str,
) -> Result<MutationResult> {
    // update the working copy and export to git
    let restored_view = restore_op.view().await?.store_view().clone();
    let current_view = tx.base_repo().view().store_view();
    let new_view = op_store::View {
        git_refs: current_view.git_refs.clone(),
        git_heads: current_view.git_heads.clone(),
        ..restored_view
    };
    tx.repo_mut().set_view(new_view);

    match ws
        .finish_transaction(tx, format!("{description_prefix}{}", restore_op.id().hex()))
        .await?
    {
        Some(new_status) => {
            let working_copy = ws.get_commit(ws.wc_id())?;
            let new_selection = Some(ws.format_header(&working_copy, None)?);
            Ok(MutationResult::Updated {
                new_status,
                new_selection,
            })
        }
        None => Ok(MutationResult::Unchanged),
    }
}

#[async_trait(?Send)]
impl Mutation for ForgetWorkspace {
    async fn execute(
        self: Box<Self>,
        ws: &mut WorkspaceSession,
        _options: &MutationOptions,
    ) -> Result<MutationResult> {
        let workspace_name: WorkspaceNameBuf = self.name.into();

        let Some(wc_id) = ws.view().get_wc_commit_id(&workspace_name) else {
            precondition!("Workspace '{}' not found", workspace_name.as_symbol());
        };
        if *workspace_name == *ws.name() {
            precondition!("Cannot forget the current workspace");
        }

        let wc_commit = ws.get_commit(wc_id)?;
        let worktree_path = ws.reachable_workspace_path(&workspace_name);

        let mut tx = ws.start_transaction().await?;
        tx.repo_mut().remove_workspace(&workspace_name).await?;

        // abandon the old WC commit if it's empty (same tree as parent merge)
        let parents = wc_commit.parents().await?;
        let parent_tree = rewrite::merge_commit_trees(tx.repo(), &parents).await?;
        if wc_commit.tree().tree_ids() == parent_tree.tree_ids() {
            tx.repo_mut().record_abandoned_commit(&wc_commit);
            tx.repo_mut().rebase_descendants().await?;
        }

        let new_status = ws
            .finish_transaction(
                tx,
                format!("forget workspace '{}'", workspace_name.as_symbol()),
            )
            .await?;

        if let Some(worktree_path) = worktree_path {
            ws.unlink_git_worktree(&worktree_path);
        }

        match new_status {
            Some(new_status) => Ok(MutationResult::Updated {
                new_status,
                new_selection: None,
            }),
            None => Ok(MutationResult::Unchanged),
        }
    }
}

#[async_trait(?Send)]
impl Mutation for RenameWorkspace {
    async fn execute(
        self: Box<Self>,
        ws: &mut WorkspaceSession,
        _options: &MutationOptions,
    ) -> Result<MutationResult> {
        if self.new_name.is_empty() {
            precondition!("New workspace name cannot be empty");
        }

        let old_name: WorkspaceNameBuf = self.name.into();
        let new_name: WorkspaceNameBuf = self.new_name.into();

        if *old_name == *new_name {
            return Ok(MutationResult::Unchanged);
        }

        if ws.view().get_wc_commit_id(&old_name).is_none() {
            precondition!("Workspace '{}' not found", old_name.as_symbol());
        }
        if ws.view().get_wc_commit_id(&new_name).is_some() {
            precondition!("Workspace '{}' already exists", new_name.as_symbol());
        }
        if *old_name != *ws.name() {
            precondition!("Can only rename the current workspace");
        }

        match ws.rename_workspace(old_name, new_name).await? {
            Some(new_status) => Ok(MutationResult::Updated {
                new_status,
                new_selection: None,
            }),
            None => Ok(MutationResult::Unchanged),
        }
    }
}

async fn read_file_content(
    store: &Arc<Store>,
    tree: &MergedTree,
    path: &RepoPath,
    materialize_options: &ConflictMaterializeOptions,
) -> Result<Vec<u8>> {
    let entry = tree.path_value(path).await?;
    match entry.into_resolved() {
        Ok(Some(TreeValue::File { id, .. })) => {
            let mut reader = store.read_file(path, &id).await?;
            let mut content = Vec::new();
            reader.read_to_end(&mut content).await?;
            Ok(content)
        }
        Ok(Some(_)) => Ok(Vec::new()),
        Ok(None) => Ok(Vec::new()),
        Err(_) => {
            // handle conflicts by materializing them
            match conflicts::materialize_tree_value(
                store,
                path,
                tree.path_value(path).await?,
                tree.labels(),
            )
            .await?
            {
                MaterializedTreeValue::FileConflict(file) => {
                    let mut content = Vec::new();
                    conflicts::materialize_merge_result(
                        &file.contents,
                        &file.labels,
                        &mut content,
                        materialize_options,
                    )?;
                    Ok(content)
                }
                _ => Ok(Vec::new()),
            }
        }
    }
}

fn classify_bookmark_push(
    bookmark_name: &str,
    remote_name: &str,
    targets: LocalAndRemoteRef,
) -> Result<Option<Diff<Option<CommitId>>>, String> {
    let push_action = refs::classify_ref_push_action(targets);
    match push_action {
        RefPushAction::AlreadyMatches => Ok(None),
        RefPushAction::Update(update) => Ok(Some(update)),
        RefPushAction::LocalConflicted => Err(format!("Bookmark {} is conflicted.", bookmark_name)),
        RefPushAction::RemoteConflicted => Err(format!(
            "Bookmark {}@{} is conflicted. Try fetching first.",
            bookmark_name, remote_name
        )),
        RefPushAction::RemoteUntracked => Err(format!(
            "Non-tracking remote bookmark {}@{} exists. Try tracking it first.",
            bookmark_name, remote_name
        )),
    }
}

/// equivalent to jj-cli's CommitsValidator (currently non-pub)
async fn find_unpushable_commit(
    ws: &WorkspaceSession<'_>,
    remote_name: &RemoteName,
    bookmark_updates: &[(RefNameBuf, Diff<Option<CommitId>>)],
) -> Result<Option<String>> {
    let new_heads = bookmark_updates
        .iter()
        .filter_map(|(_, update)| update.after.clone())
        .collect_vec();
    if new_heads.is_empty() {
        return Ok(None);
    }

    // includes refs which aren't being pushed, because their ancestors are already public
    let known_heads = ws
        .view()
        .remote_bookmarks(remote_name)
        .chain(ws.view().remote_tags(remote_name))
        .flat_map(|(_, remote_ref)| remote_ref.target.present_adds())
        .cloned()
        .chain([ws.repo().store().root_commit_id().clone()])
        .collect_vec();

    let private_revset_str = ws.settings().get_string("git.private-commits")?;
    let private_revset = ws
        .evaluate_revset_str(&private_revset_str)
        .context("evaluate git.private-commits")?;
    let is_private = private_revset.containing_fn();

    let new_commits = revset::walk_revs(ws.repo(), &new_heads, &known_heads)?;
    let mut commits = new_commits.stream().commits(ws.repo().store());
    while let Some(commit) = commits.try_next().await? {
        let mut reasons = vec![];
        if commit.description().is_empty() {
            reasons.push("it has no description".to_owned());
        }
        if commit.author().name.is_empty()
            || commit.author().email.is_empty()
            || commit.committer().name.is_empty()
            || commit.committer().email.is_empty()
        {
            reasons.push("it has no author and/or committer set".to_owned());
        }
        if commit.has_conflict() {
            reasons.push("it has conflicts".to_owned());
        }
        if is_private(commit.id()).await? {
            reasons.push(format!(
                "it is private (git.private-commits: '{private_revset_str}')"
            ));
        }
        if !reasons.is_empty() {
            return Ok(Some(format!(
                "Won't push revision {} since {}",
                ws.format_change_id(commit.id(), commit.change_id()).prefix,
                reasons.join(" and ")
            )));
        }
    }

    Ok(None)
}

pub(crate) use precondition;

#[cfg(all(test, not(feature = "ts-rs")))]
mod tests {
    use super::*;
    use crate::{
        messages::{
            RevSet, StoreRef,
            mutations::{CreateRevision, DescribeRevision, MoveRef},
            queries::RevsResult,
        },
        worker::{
            WorkerSession, queries,
            tests::{get_by_chid, mkrepo, query_by_id, revs},
        },
    };
    use anyhow::Result;
    use assert_matches::assert_matches;
    use jj_lib::ref_name::WorkspaceName;
    use jj_lib::str_util::StringMatcher;
    use std::fs;

    #[tokio::test]
    async fn immutability_of_bookmark() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        let immutable_matcher = StringMatcher::Exact("immutable_bookmark".to_string());
        let (_, ref_at_start) = ws
            .view()
            .local_bookmarks_matching(&immutable_matcher)
            .next()
            .unwrap();
        let ref_at_start = ref_at_start.as_normal().unwrap().clone();
        assert_matches!(ws.check_immutable([ref_at_start.clone()]), Ok(true));

        let header = queries::query_revision(&ws, &revs::immutable_bookmark())?
            .expect("immutable_bookmark exists");
        let immutable_bm = header
            .refs
            .iter()
            .find(|r| {
                matches!(
                    r,
                    StoreRef::LocalBookmark {
                        bookmark_name,
                        ..
                        } if bookmark_name == "immutable_bookmark"
                )
            })
            .unwrap();

        let MutationResult::Updated {
            new_selection: Some(new_selection),
            ..
        } = CreateRevision {
            set: RevSet::singleton(revs::working_copy()),
        }
        .execute_unboxed(&mut ws)
        .await?
        else {
            panic!("Creating new revision didn't update the selection");
        };

        MoveRef {
            r#ref: immutable_bm.clone(),
            to_id: new_selection.id.clone(),
        }
        .execute_unboxed(&mut ws)
        .await?;

        let (_, after_change) = ws
            .view()
            .local_bookmarks_matching(&immutable_matcher)
            .next()
            .unwrap();
        let after_change = after_change.as_normal().unwrap().clone();
        assert_ne!(ref_at_start, after_change);

        assert_matches!(ws.check_immutable([after_change]), Ok(true));

        Ok(())
    }

    #[tokio::test]
    async fn immutable_workspace_head() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        let immutable_matcher = StringMatcher::Exact("immutable_bookmark".to_string());

        let header = queries::query_revision(&ws, &revs::immutable_bookmark())?
            .expect("immutable_bookmark exists");
        let immutable_bm = header
            .refs
            .iter()
            .find(|r| {
                matches!(
                    r,
                    StoreRef::LocalBookmark {
                        bookmark_name,
                        ..
                        } if bookmark_name == "immutable_bookmark"
                )
            })
            .unwrap();

        let working_copy = revs::working_copy();
        MoveRef {
            r#ref: immutable_bm.clone(),
            to_id: working_copy,
        }
        .execute_unboxed(&mut ws)
        .await?;

        let (_, after_change) = ws
            .view()
            .local_bookmarks_matching(&immutable_matcher)
            .next()
            .unwrap();
        let after_change = after_change.as_normal().unwrap().clone();

        // rev containing the bookmark is now immutable:
        assert_matches!(ws.check_immutable([after_change]), Ok(true));

        // checked-out rev is not immutable (because we made a new one):
        let current_ws_heads: Vec<jj_lib::backend::CommitId> =
            ws.repo().view().wc_commit_ids().values().cloned().collect();
        assert_matches!(ws.check_immutable(current_ws_heads), Ok(false));

        Ok(())
    }

    // XXX possibly this should be a session test using the ExecuteSnapshot event
    #[tokio::test]
    async fn snapshot_respects_auto_track_config() -> Result<()> {
        let repo = mkrepo();

        // Configure snapshot.auto-track to only track .txt files
        let config_path = repo.path().join(".jj/repo/config.toml");
        let config_content = r#"
[snapshot]
auto-track = "glob:*.txt"
"#;
        fs::write(&config_path, config_content).unwrap();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        // Write two new files, one tracked and one untracked
        fs::write(repo.path().join("tracked.txt"), "tracked content").unwrap();
        fs::write(repo.path().join("untracked.dat"), "untracked content").unwrap();

        // Trigger a snapshot by describing the revision
        DescribeRevision {
            id: revs::working_copy(),
            new_description: "test auto-track".to_owned(),
            reset_author: false,
        }
        .execute_unboxed(&mut ws)
        .await?;

        // Verify: only the .txt file should have been tracked
        let rev = query_by_id(&ws, revs::working_copy()).await?;
        match rev {
            RevsResult::Detail { changes, .. } => {
                assert_eq!(changes.len(), 1);
                assert_eq!(changes[0].path.repo_path, "tracked.txt");
            }
            _ => panic!("Expected working copy to exist"),
        }

        // Verify: the .dat file should exist, but be untracked
        assert!(repo.path().join("untracked.dat").exists());

        Ok(())
    }

    #[tokio::test]
    async fn forget_workspace_via_mutation() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        ws.add_workspace("second".to_owned(), repo.path().join("second-workspace"))
            .await?;
        assert!(
            ws.view()
                .get_wc_commit_id(WorkspaceName::new("second"))
                .is_some()
        );

        let result = ForgetWorkspace {
            name: "second".to_owned(),
        }
        .execute_unboxed(&mut ws)
        .await?;

        assert_matches!(result, MutationResult::Updated { .. });
        assert!(
            ws.view()
                .get_wc_commit_id(WorkspaceName::new("second"))
                .is_none()
        );

        Ok(())
    }

    #[tokio::test]
    async fn forget_workspace_abandons_empty_wc() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        ws.add_workspace("second".to_owned(), repo.path().join("second-workspace"))
            .await?;

        let count_before = queries::query_log(&ws, "all()", 100)?.rows.len();

        ForgetWorkspace {
            name: "second".to_owned(),
        }
        .execute_unboxed(&mut ws)
        .await?;

        let count_after = queries::query_log(&ws, "all()", 100)?.rows.len();
        assert_eq!(
            count_before - 1,
            count_after,
            "empty WC commit should be abandoned"
        );

        Ok(())
    }

    #[tokio::test]
    async fn forget_workspace_can_be_undone() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        let second_path = repo.path().join("second-workspace");
        ws.add_workspace("second".to_owned(), second_path.clone())
            .await?;

        ForgetWorkspace {
            name: "second".to_owned(),
        }
        .execute_unboxed(&mut ws)
        .await?;
        assert!(ws.workspace_root("second".to_owned()).is_err());

        let result = UndoOperation.execute_unboxed(&mut ws).await?;
        assert_matches!(result, MutationResult::Updated { .. });

        // the recorded path survives the forget, so the restored workspace can still be found
        assert_eq!(
            ws.workspace_root("second".to_owned())?,
            dunce::canonicalize(&second_path)?
        );

        Ok(())
    }

    async fn describe_wc(ws: &mut WorkspaceSession<'_>, description: &str) -> Result<()> {
        DescribeRevision {
            id: revs::working_copy(),
            new_description: description.to_owned(),
            reset_author: false,
        }
        .execute_unboxed(ws)
        .await?;
        Ok(())
    }

    fn wc_description(ws: &WorkspaceSession) -> Result<String> {
        Ok(get_by_chid(ws, &revs::working_copy())?
            .description()
            .to_owned())
    }

    fn can_redo(result: &MutationResult) -> bool {
        match result {
            MutationResult::Updated { new_status, .. } => new_status.can_redo,
            _ => panic!("expected an update, got {result:?}"),
        }
    }

    #[tokio::test]
    async fn undo_and_redo_are_sequential() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;
        let original = wc_description(&ws)?;

        describe_wc(&mut ws, "first\n").await?;
        describe_wc(&mut ws, "second\n").await?;

        let result = UndoOperation.execute_unboxed(&mut ws).await?;
        assert!(can_redo(&result));
        assert_eq!(wc_description(&ws)?, "first\n");

        UndoOperation.execute_unboxed(&mut ws).await?;
        assert_eq!(wc_description(&ws)?, original);

        let result = RedoOperation.execute_unboxed(&mut ws).await?;
        assert!(can_redo(&result));
        assert_eq!(wc_description(&ws)?, "first\n");

        let result = RedoOperation.execute_unboxed(&mut ws).await?;
        assert!(!can_redo(&result));
        assert_eq!(wc_description(&ws)?, "second\n");

        let result = RedoOperation.execute_unboxed(&mut ws).await?;
        assert_matches!(result, MutationResult::PreconditionError { message } if message.contains("Nothing to redo"));

        Ok(())
    }

    #[tokio::test]
    async fn new_operation_discards_redo() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        describe_wc(&mut ws, "undone\n").await?;
        UndoOperation.execute_unboxed(&mut ws).await?;
        describe_wc(&mut ws, "replacement\n").await?;
        assert!(!ws.format_status().can_redo);

        let result = RedoOperation.execute_unboxed(&mut ws).await?;
        assert_matches!(result, MutationResult::PreconditionError { message } if message.contains("Nothing to redo"));
        assert_eq!(wc_description(&ws)?, "replacement\n");

        Ok(())
    }

    #[tokio::test]
    async fn undo_refuses_operation_from_other_workspace() -> Result<()> {
        let repo = mkrepo();
        // outside the first workspace, so that it doesn't get snapshotted there
        let second_dir = tempfile::tempdir()?;
        let second_path = second_dir.path().join("second");

        {
            let mut session = WorkerSession::default();
            let mut ws = session.load_workspace(repo.path()).await?;
            ws.add_workspace("second".to_owned(), second_path.clone())
                .await?;
        }

        {
            let mut session = WorkerSession::default();
            let mut ws = session.load_workspace(&second_path).await?;
            let wc = ws.get_commit(ws.wc_id())?;
            DescribeRevision {
                id: ws.format_id(&wc),
                new_description: "described in second".to_owned(),
                reset_author: false,
            }
            .execute_unboxed(&mut ws)
            .await?;
        }

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;
        let result = UndoOperation.execute_unboxed(&mut ws).await?;

        assert_matches!(result, MutationResult::PreconditionError { message } if message.contains("performed in workspace second"));

        Ok(())
    }

    #[tokio::test]
    async fn forget_workspace_rejects_current() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        let result = ForgetWorkspace {
            name: ws.name().as_str().to_owned(),
        }
        .execute_unboxed(&mut ws)
        .await?;

        assert_matches!(result, MutationResult::PreconditionError { message } if message.contains("current workspace"));

        Ok(())
    }

    #[tokio::test]
    async fn forget_workspace_rejects_nonexistent() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        let result = ForgetWorkspace {
            name: "nonexistent".to_owned(),
        }
        .execute_unboxed(&mut ws)
        .await?;

        assert_matches!(result, MutationResult::PreconditionError { message } if message.contains("not found"));

        Ok(())
    }

    #[tokio::test]
    async fn rename_workspace_via_mutation() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        let old_name = ws.name().as_str().to_owned();

        let result = RenameWorkspace {
            name: old_name.clone(),
            new_name: "renamed".to_owned(),
        }
        .execute_unboxed(&mut ws)
        .await?;

        assert_matches!(result, MutationResult::Updated { .. });
        assert_eq!(ws.name().as_str(), "renamed");
        assert!(
            ws.view()
                .get_wc_commit_id(WorkspaceName::new(&old_name))
                .is_none()
        );
        assert!(
            ws.view()
                .get_wc_commit_id(WorkspaceName::new("renamed"))
                .is_some()
        );

        // `@` is resolved against the workspace name, so it has to follow the rename
        let wc = ws.resolve_multiple(ws.evaluate_revset_str("@")?)?;
        assert_eq!(wc.len(), 1);
        assert_eq!(wc[0].id(), ws.wc_id());

        Ok(())
    }

    #[tokio::test]
    async fn rename_workspace_same_name_is_unchanged() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        let name = ws.name().as_str().to_owned();

        let result = RenameWorkspace {
            name: name.clone(),
            new_name: name,
        }
        .execute_unboxed(&mut ws)
        .await?;

        assert_matches!(result, MutationResult::Unchanged);

        Ok(())
    }

    #[tokio::test]
    async fn rename_workspace_rejects_empty_name() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        let result = RenameWorkspace {
            name: ws.name().as_str().to_owned(),
            new_name: "".to_owned(),
        }
        .execute_unboxed(&mut ws)
        .await?;

        assert_matches!(result, MutationResult::PreconditionError { message } if message.contains("cannot be empty"));

        Ok(())
    }

    #[tokio::test]
    async fn rename_workspace_rejects_duplicate_name() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        ws.add_workspace("other".to_owned(), repo.path().join("other-workspace"))
            .await?;

        let result = RenameWorkspace {
            name: ws.name().as_str().to_owned(),
            new_name: "other".to_owned(),
        }
        .execute_unboxed(&mut ws)
        .await?;

        assert_matches!(result, MutationResult::PreconditionError { message } if message.contains("already exists"));

        Ok(())
    }

    #[tokio::test]
    async fn rename_workspace_rejects_non_current() -> Result<()> {
        let repo = mkrepo();

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        ws.add_workspace("other".to_owned(), repo.path().join("other-workspace"))
            .await?;

        let result = RenameWorkspace {
            name: "other".to_owned(),
            new_name: "renamed".to_owned(),
        }
        .execute_unboxed(&mut ws)
        .await?;

        assert_matches!(result, MutationResult::PreconditionError { message } if message.contains("current workspace"));

        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn external_diff_rejects_escaping_path() -> Result<()> {
        use crate::messages::TreePath;

        let repo = mkrepo();
        let outside = tempfile::tempdir()?;
        let target = dunce::canonicalize(outside.path())?.join("target.txt");
        fs::write(&target, "untouched")?;

        let mut session = WorkerSession::default();
        let mut ws = session.load_workspace(repo.path()).await?;

        // if the path were accepted, this keeps the developer's own diff tool from opening
        ws.override_config(r#"ui.diff-formatter = ["gg-test-nonexistent-tool"]"#)
            .await?;

        // extra parent components stop at the filesystem root, so the temp dir's depth is irrelevant
        let repo_path = format!("{}{}", [".."; 40].join("/"), target.display());
        let result = ExternalDiff {
            id: revs::hunk_child_single(),
            path: TreePath {
                repo_path,
                relative_path: "".into(),
            },
        }
        .execute_unboxed(&mut ws)
        .await;

        // files are written on a background thread, so an accepted path needs time to do damage
        if result.is_ok() {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        assert_eq!(fs::read_to_string(&target)?, "untouched");
        assert!(result.is_err());

        Ok(())
    }
}
