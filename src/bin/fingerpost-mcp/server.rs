// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The main type of the MCP shell: it connects the three tools to rmcp and runs each call.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use fingerpost::error::ErrorChain;
use fingerpost::{Fingerpost, RenderOptions};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use tokio::task::JoinError;

use crate::description::{
    EDIT_DESCRIPTION, FIND_DESCRIPTION, READ_DESCRIPTION, SERVER_INSTRUCTIONS,
};
use crate::error::{ServerError, ToolError};
use crate::input::{
    EDIT_SCHEMA, EditInput, FIND_SCHEMA, FindInput, PreparedInput, READ_SCHEMA, ReadInput,
};
use crate::locks::PathLocks;
use crate::tool;

/// The MCP server: the shared [`Fingerpost`], the startup output byte limit, and the locks of
/// the files being edited.
#[derive(Debug)]
pub struct Server {
    fingerpost: Arc<Fingerpost>,
    limit: u64,
    path_locks: Arc<PathLocks>,
}

#[tool_router]
impl Server {
    /// Stores the [`Fingerpost`] and output byte limit prepared at startup; no file is locked
    /// yet. It reads no file.
    #[must_use]
    pub fn new(fingerpost: Fingerpost, limit: u64) -> Self {
        Server {
            fingerpost: Arc::new(fingerpost),
            limit,
            path_locks: Arc::new(PathLocks::new()),
        }
    }

    /// Serves over standard input and output until the client disconnects.
    ///
    /// # Errors
    ///
    /// A failed handshake returns `ServerError::Handshake`. Failure to join the service
    /// task returns `ServerError::ServiceTaskJoinFailed`. Any returned quit reason is `Ok`.
    pub async fn run(self) -> Result<(), ServerError> {
        let service = self
            .serve(rmcp::transport::stdio())
            .await
            .map_err(Box::new)?;
        service.waiting().await?;
        Ok(())
    }

    #[tool(
        description = FIND_DESCRIPTION,
        input_schema = FIND_SCHEMA.clone(),
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn doc_find(
        &self,
        Parameters(PreparedInput(mut input)): Parameters<PreparedInput<FindInput>>,
    ) -> CallToolResult {
        let path = std::mem::take(&mut input.path);
        let result = self
            .run_read_only_tool(path, move |path, fingerpost, render_options| {
                tool::doc_find(path, &input, fingerpost, render_options)
            })
            .await;
        Self::tool_result(result)
    }

    #[tool(
        description = READ_DESCRIPTION,
        input_schema = READ_SCHEMA.clone(),
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn doc_read(
        &self,
        Parameters(PreparedInput(mut input)): Parameters<PreparedInput<ReadInput>>,
    ) -> CallToolResult {
        let path = std::mem::take(&mut input.path);
        let result = self
            .run_read_only_tool(path, move |path, fingerpost, render_options| {
                tool::doc_read(path, &input, fingerpost, render_options)
            })
            .await;
        Self::tool_result(result)
    }

    #[tool(
        description = EDIT_DESCRIPTION,
        input_schema = EDIT_SCHEMA.clone(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn doc_edit(
        &self,
        Parameters(PreparedInput(input)): Parameters<PreparedInput<EditInput>>,
        request: RequestContext<RoleServer>,
    ) -> CallToolResult {
        let cancellation = request.ct;
        let result = self
            .edit_with_path_lock(input, cancellation.clone().cancelled_owned(), move || {
                cancellation.is_cancelled()
            })
            .await;
        Self::tool_result(result)
    }

    /// Runs a tool that writes nothing: `f` runs at once, side by side with other calls, on the
    /// path once it is checked.
    async fn run_read_only_tool<F>(&self, path: PathBuf, f: F) -> Result<String, ToolError>
    where
        F: FnOnce(&Path, &Fingerpost, RenderOptions) -> Result<String, ToolError> + Send + 'static,
    {
        check_path(&path)?;
        self.run_blocking_tool(
            move |fingerpost, render_options| f(&path, fingerpost, render_options),
            ToolError::TaskJoinFailed,
        )
        .await
    }

    /// Checks the path, waits for its lock, and edits the locked file. The call leaves the
    /// queue as soon as `cancelled` completes; `is_cancelled` looks once more under the lock, on
    /// the blocking thread, before the document is opened. Once started, the edit holds the lock
    /// to completion even if the caller stops waiting. When the blocking task does not finish,
    /// whether the edit was written is not known.
    async fn edit_with_path_lock(
        &self,
        EditInput { path, edits }: EditInput,
        cancelled: impl Future<Output = ()> + Send,
        is_cancelled: impl Fn() -> bool + Send + 'static,
    ) -> Result<String, ToolError> {
        check_path(&path)?;
        let target = tokio::select! {
            biased;
            () = cancelled => return Err(ToolError::CancelledBeforeExecution),
            target = self.path_locks.acquire(&path) => target?,
        };
        self.run_blocking_tool(
            move |fingerpost, render_options| {
                if is_cancelled() {
                    return Err(ToolError::CancelledBeforeExecution);
                }
                tool::doc_edit(&target, &edits, fingerpost, render_options)
            },
            ToolError::EditOutcomeUnknown,
        )
        .await
    }

    /// Runs `f` on a blocking thread with the [`Fingerpost`] and render options every call
    /// shares. A task that does not finish, by a panic too, is the error `join_failed` makes of
    /// it.
    async fn run_blocking_tool<F>(
        &self,
        f: F,
        join_failed: fn(JoinError) -> ToolError,
    ) -> Result<String, ToolError>
    where
        F: FnOnce(&Fingerpost, RenderOptions) -> Result<String, ToolError> + Send + 'static,
    {
        let fingerpost = Arc::clone(&self.fingerpost);
        let render_options = RenderOptions::new().limit(Some(self.limit));
        let task = tokio::task::spawn_blocking(move || f(&fingerpost, render_options));
        task.await.unwrap_or_else(|error| Err(join_failed(error)))
    }

    /// The only place that builds a tool result and sets `isError`. Only a call error is marked.
    /// The same class as command-line exit code 2 uses the same text the command line writes
    /// to stderr. A business failure stays in the `Ok` text as `@error` and is not `isError`.
    fn tool_result(result: Result<String, ToolError>) -> CallToolResult {
        match result {
            Ok(content) => CallToolResult::success(vec![ContentBlock::text(content)]),
            Err(error) => {
                let text = format!("{}\n", ErrorChain::new(&error));
                CallToolResult::error(vec![ContentBlock::text(text)])
            }
        }
    }
}

/// Generates `call_tool` and `list_tools`. `get_info` is written here: the macro's
/// `instructions` argument accepts only a literal, and the text is [`SERVER_INSTRUCTIONS`].
#[tool_handler]
#[expect(
    clippy::unused_async_trait_impl,
    reason = "#[tool_handler] generates list_tools as an async fn that does not await, and the macro cannot be changed"
)]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "fingerpost-mcp",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(SERVER_INSTRUCTIONS)
    }
}

/// Rejects a non-empty relative `path` without touching the file system. The empty path passes so
/// the library reports it uniformly.
fn check_path(path: &Path) -> Result<(), ToolError> {
    if !path.as_os_str().is_empty() && !path.is_absolute() {
        return Err(ToolError::PathNotAbsolute);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::future::pending;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::mpsc;

    use fingerpost::Fingerpost;
    use fingerpost::error::ErrorChain;
    use rmcp::handler::server::wrapper::Parameters;
    use rmcp::model::{CallToolResult, ContentBlock, JsonObject};
    use tokio::sync::oneshot;

    use crate::description::SERVER_INSTRUCTIONS;
    use crate::error::ToolError;
    use crate::input::{EditInput, EditSpec, FindInput, PreparedInput, ReadInput};
    use crate::locks::LockedTarget;
    use crate::test_support::{runtime, wait_until};

    use super::Server;

    const TOOL_NAMES: [&str; 3] = ["doc_find", "doc_read", "doc_edit"];
    const TEXT: &[u8] = b"# Notes\n\nold\n";
    /// [`TEXT`] after the edit of [`replace_old`].
    const EDITED: &[u8] = b"# Notes\n\nnew\n";

    fn server() -> Arc<Server> {
        Arc::new(Server::new(Fingerpost::new(), 32 * 1024))
    }

    async fn lock(server: &Server, path: &Path) -> LockedTarget {
        server.path_locks.acquire(path).await.unwrap()
    }

    fn replace_old(path: PathBuf) -> EditInput {
        EditInput {
            path,
            edits: vec![EditSpec {
                section: None,
                old: "old".to_owned(),
                new: "new".to_owned(),
                all: false,
                end: None,
            }],
        }
    }

    /// An edit that is not cancelled; `before_open` runs under the path lock, on the blocking
    /// thread, before the document is opened.
    async fn edit(
        server: &Server,
        input: EditInput,
        before_open: impl Fn() + Send + 'static,
    ) -> CallToolResult {
        let result = server.edit_with_path_lock(input, pending(), move || {
            before_open();
            false
        });
        Server::tool_result(result.await)
    }

    async fn call_tool(server: &Server, name: &str, path: PathBuf) -> CallToolResult {
        match name {
            "doc_find" => {
                server
                    .doc_find(Parameters(PreparedInput(FindInput {
                        path,
                        patterns: vec!["word".to_owned()],
                        section: None,
                        regex: false,
                        whole: false,
                    })))
                    .await
            }
            "doc_read" => {
                server
                    .doc_read(Parameters(PreparedInput(ReadInput {
                        path,
                        sections: Vec::new(),
                        lines: Vec::new(),
                    })))
                    .await
            }
            "doc_edit" => edit(server, replace_old(path), || {}).await,
            other => panic!("no tool method named {other}"),
        }
    }

    fn assert_call_error(result: &CallToolResult, call_error: &str) {
        assert_eq!(result.is_error, Some(true));
        assert_eq!(result.content.len(), 1);
        let text = result
            .content
            .first()
            .and_then(ContentBlock::as_text)
            .map(|text| text.text.as_str());
        let expected = format!("{call_error}\n");
        assert_eq!(text, Some(expected.as_str()));
    }

    #[test]
    fn every_tool_reports_that_a_relative_path_must_be_absolute() {
        let not_absolute = ErrorChain::new(&ToolError::PathNotAbsolute).to_string();
        runtime().block_on(async {
            let server = server();
            for name in TOOL_NAMES {
                for relative in ["notes.md", "./notes.md", "sub/notes.md", "-"] {
                    let result = call_tool(&server, name, relative.into()).await;
                    assert_call_error(&result, &not_absolute);
                }
            }
        });
    }

    /// The only blocking thread is taken, so a call that needs one cannot end.
    #[test]
    fn relative_path_is_refused_without_a_blocking_thread() {
        let not_absolute = ErrorChain::new(&ToolError::PathNotAbsolute).to_string();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let server = server();
            let (release, released) = mpsc::channel::<()>();
            let (started, start) = oneshot::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                released.recv().unwrap();
            });
            start.await.unwrap();
            for name in TOOL_NAMES {
                let called = Arc::clone(&server);
                let call =
                    tokio::spawn(async move { call_tool(&called, name, "notes.md".into()).await });
                let refused = wait_until(|| call.is_finished()).await;
                if !refused {
                    release.send(()).unwrap();
                }
                assert!(
                    refused,
                    "{name} needed a blocking thread for a relative path"
                );
                assert_call_error(&call.await.unwrap(), &not_absolute);
            }
            release.send(()).unwrap();
            blocker.await.unwrap();
        });
    }

    /// The relative path leads to a file another call has locked, from the directory the test
    /// runs in.
    #[test]
    fn relative_edit_path_is_refused_without_waiting_for_a_lock() {
        let not_absolute = ErrorChain::new(&ToolError::PathNotAbsolute).to_string();
        let relative = PathBuf::from("Cargo.toml");
        let absolute = std::env::current_dir().unwrap().join(&relative);
        assert!(relative.is_file() && absolute.is_file());
        runtime().block_on(async {
            let server = server();
            let held = lock(&server, &absolute).await;
            let called = Arc::clone(&server);
            let call =
                tokio::spawn(async move { edit(&called, replace_old(relative), || {}).await });
            assert!(
                wait_until(|| call.is_finished()).await,
                "a relative path waited for a path lock before it was refused"
            );
            assert_call_error(&call.await.unwrap(), &not_absolute);
            assert_eq!(
                crate::locks::tests::place_count(&server.path_locks, held.lock_key()),
                1
            );
        });
    }

    #[test]
    fn every_tool_reports_an_empty_path() {
        runtime().block_on(async {
            let server = server();
            for name in TOOL_NAMES {
                let result = call_tool(&server, name, PathBuf::new()).await;
                assert_call_error(&result, "error: path cannot be empty");
            }
        });
    }

    #[test]
    fn cancellation_under_the_lock_precedes_opening_the_document() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.md");
        runtime().block_on(async {
            let error = server()
                .edit_with_path_lock(replace_old(path), pending(), || true)
                .await
                .unwrap_err();
            assert!(
                matches!(error, ToolError::CancelledBeforeExecution),
                "{error:?}"
            );
        });
    }

    #[test]
    fn cancelled_edit_leaves_the_queue_while_the_lock_is_still_held() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.md");
        std::fs::write(&path, TEXT).unwrap();
        runtime().block_on(async {
            let server = server();
            let held = lock(&server, &path).await;
            let target = held.lock_key();
            let (cancel, cancelled) = oneshot::channel::<()>();
            let called = Arc::clone(&server);
            let input = replace_old(path.clone());
            let call = tokio::spawn(async move {
                let cancelled = async { cancelled.await.unwrap() };
                called.edit_with_path_lock(input, cancelled, || false).await
            });
            assert!(
                wait_until(|| crate::locks::tests::place_count(&server.path_locks, target) == 2)
                    .await,
                "the edit did not start to wait for the lock"
            );
            assert!(!call.is_finished());
            cancel.send(()).unwrap();
            assert!(
                wait_until(|| call.is_finished()).await,
                "the cancelled edit still waits for the lock"
            );
            assert_call_error(
                &Server::tool_result(call.await.unwrap()),
                "error: tool call cancelled",
            );
            assert_eq!(
                crate::locks::tests::place_count(&server.path_locks, target),
                1
            );

            // The next edit takes its turn, and only its change is written.
            let called = Arc::clone(&server);
            let input = replace_old(path.clone());
            let next = tokio::spawn(async move { edit(&called, input, || {}).await });
            assert!(
                wait_until(|| crate::locks::tests::place_count(&server.path_locks, target) == 2)
                    .await
            );
            assert_eq!(std::fs::read(&path).unwrap(), TEXT);
            drop(held);
            assert_eq!(next.await.unwrap().is_error, Some(false));
            assert_eq!(std::fs::read(&path).unwrap(), EDITED);
        });
    }

    /// The edit stops under the lock, before it opens the document, until it is released. By
    /// then its request is cancelled and nobody waits for its result.
    #[test]
    fn edit_that_started_holds_the_lock_until_it_has_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.md");
        std::fs::write(&path, TEXT).unwrap();
        runtime().block_on(async {
            let server = server();
            let (cancel, cancelled) = oneshot::channel::<()>();
            let (started, start) = mpsc::channel();
            let (release, released) = mpsc::channel::<()>();
            let called = Arc::clone(&server);
            let input = replace_old(path.clone());
            let call = tokio::spawn(async move {
                let cancelled = async { cancelled.await.unwrap() };
                called
                    .edit_with_path_lock(input, cancelled, move || {
                        started.send(()).unwrap();
                        released.recv().unwrap();
                        false
                    })
                    .await
            });
            assert!(wait_until(|| start.try_recv().is_ok()).await);
            // The wait for the lock is over, and with it the wait for the cancellation.
            assert!(cancel.send(()).is_err());
            call.abort();
            assert!(call.await.unwrap_err().is_cancelled());

            let waiting = Arc::clone(&server);
            let waiting_path = path.clone();
            let next = tokio::spawn(async move { lock(&waiting, &waiting_path).await });
            let target = std::fs::canonicalize(&path).unwrap();
            assert!(
                wait_until(|| crate::locks::tests::place_count(&server.path_locks, &target) == 2)
                    .await
            );
            assert!(!next.is_finished());
            assert_eq!(std::fs::read(&path).unwrap(), TEXT);

            release.send(()).unwrap();
            let held = next.await.unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), EDITED);
            // The blocking thread frees the mutex just before it gives up its place.
            assert!(
                wait_until(|| crate::locks::tests::place_count(
                    &server.path_locks,
                    held.lock_key()
                ) == 1)
                .await,
                "the edit kept its place in the queue"
            );
        });
    }

    /// The link is pointed at a file another call has locked once the edit holds the lock of the
    /// file it led to: neither file is written.
    #[cfg(unix)]
    #[test]
    fn edit_whose_link_changes_under_the_lock_writes_neither_file() {
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked.md");
        let other = dir.path().join("other.md");
        let link = dir.path().join("link.md");
        std::fs::write(&locked, TEXT).unwrap();
        std::fs::write(&other, TEXT).unwrap();
        std::os::unix::fs::symlink(&other, &link).unwrap();

        runtime().block_on(async {
            let server = server();
            let held = lock(&server, &locked).await;
            let (changed_link, new_target) = (link.clone(), locked.clone());
            let result = edit(&server, replace_old(link.clone()), move || {
                std::fs::remove_file(&changed_link).unwrap();
                std::os::unix::fs::symlink(&new_target, &changed_link).unwrap();
            })
            .await;
            assert_eq!(
                std::fs::read(&locked).unwrap(),
                TEXT,
                "the edit wrote a file whose lock another call holds: {result:?}"
            );
            assert_eq!(std::fs::read(&other).unwrap(), TEXT);
            assert_call_error(
                &result,
                &format!(
                    "error: file '{}' changed while reading; run again",
                    link.display()
                ),
            );
            drop(held);

            // Run again, it edits the file the link leads to now.
            let result = edit(&server, replace_old(link), || {}).await;
            assert_eq!(result.is_error, Some(false));
            assert_eq!(std::fs::read(&locked).unwrap(), EDITED);
            assert_eq!(std::fs::read(&other).unwrap(), TEXT);
            let names = std::fs::read_dir(dir.path()).unwrap().count();
            assert_eq!(names, 3, "a temporary file was left behind");
        });
    }

    /// `is_cancelled` runs on the blocking thread of the edit; a panic there stands for an
    /// edit worker that does not finish, after which the call cannot tell whether it wrote.
    #[test]
    fn edit_whose_worker_does_not_finish_reports_an_unknown_write_outcome() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.md");
        std::fs::write(&path, TEXT).unwrap();
        runtime().block_on(async {
            let server = server();
            let input = replace_old(path.clone());
            let result = edit(&server, input, || panic!("edit worker panicked")).await;
            assert_eq!(result.is_error, Some(true));
            let text = result
                .content
                .first()
                .and_then(ContentBlock::as_text)
                .map(|text| text.text.as_str())
                .unwrap_or_default();
            assert!(
                text.starts_with("error: write outcome unknown; verify before retrying\n"),
                "{text}"
            );
            assert!(!text.contains("applied="), "{text}");
            assert!(!text.contains("@edited"), "{text}");
        });
        assert_eq!(std::fs::read(&path).unwrap(), TEXT);
    }

    #[test]
    fn every_call_shares_the_one_fingerpost() {
        runtime().block_on(async {
            let server = server();
            let shared = format!("{:p}", Arc::as_ptr(&server.fingerpost));
            for _ in 0..2 {
                let text = server
                    .run_blocking_tool(
                        |fingerpost, _| Ok(format!("{:p}", std::ptr::from_ref(fingerpost))),
                        ToolError::TaskJoinFailed,
                    )
                    .await
                    .unwrap();
                assert_eq!(text, shared);
            }
        });
    }

    /// One argument as the instructions name it: `name`, `name[]`, or `name[{…}]` with the
    /// fields of the objects in the array.
    #[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
    struct Argument {
        name: String,
        is_array: bool,
        fields: BTreeSet<Argument>,
    }

    impl Argument {
        /// The arguments of the object schema `schema`; an array of objects lists their fields.
        fn from_schema(schema: &JsonObject) -> BTreeSet<Self> {
            assert!(!schema.contains_key("$defs"), "objects are inlined");
            let properties = schema["properties"].as_object().unwrap();
            properties
                .iter()
                .map(|(name, property)| {
                    let items = property.get("items");
                    let fields = items
                        .and_then(|items| items.as_object())
                        .filter(|items| items.contains_key("properties"))
                        .map(Self::from_schema)
                        .unwrap_or_default();
                    Self {
                        name: name.clone(),
                        is_array: items.is_some(),
                        fields,
                    }
                })
                .collect()
        }

        /// The arguments of `list`, written `a, b[], c[{d, e}]`.
        fn parse_list(list: &str) -> BTreeSet<Self> {
            let mut parts = vec![String::new()];
            let mut depth = 0_usize;
            for c in list.chars() {
                match c {
                    '{' | '[' => depth += 1,
                    '}' | ']' => depth -= 1,
                    ',' if depth == 0 => {
                        parts.push(String::new());
                        continue;
                    }
                    _ => {}
                }
                parts.last_mut().unwrap().push(c);
            }
            parts.iter().map(|part| Self::parse(part.trim())).collect()
        }

        fn parse(text: &str) -> Self {
            if let Some((name, fields)) = text.split_once("[{") {
                let fields = fields.strip_suffix("}]").unwrap();
                return Self {
                    name: name.to_owned(),
                    is_array: true,
                    fields: Self::parse_list(fields),
                };
            }
            let (name, is_array) = match text.strip_suffix("[]") {
                Some(name) => (name, true),
                None => (text, false),
            };
            Self {
                name: name.to_owned(),
                is_array,
                fields: BTreeSet::new(),
            }
        }
    }

    #[test]
    fn instructions_name_every_argument_of_the_input_schemas() {
        let line = SERVER_INSTRUCTIONS.lines().last().unwrap();
        let line = line.strip_prefix("Arguments: ").unwrap();
        let named: BTreeMap<String, BTreeSet<Argument>> = line
            .split("; ")
            .filter_map(|part| {
                let (tool, list) = part.split_once('{')?;
                Some((
                    tool.to_owned(),
                    Argument::parse_list(list.strip_suffix('}')?),
                ))
            })
            .collect();
        let listed: BTreeMap<String, BTreeSet<Argument>> = Server::tool_router()
            .list_all()
            .iter()
            .map(|tool| {
                (
                    tool.name.clone().into_owned(),
                    Argument::from_schema(&tool.input_schema),
                )
            })
            .collect();
        assert_eq!(named, listed);
        assert!(line.ends_with("; path is absolute."), "{line}");
    }

    #[test]
    fn instructions_schema_lookup_line_matches_the_tool_count() {
        let lines: Vec<&str> = SERVER_INSTRUCTIONS.lines().collect();
        assert_eq!(lines.len(), 6);
        let lookup = lines[3];
        let count: usize = lookup
            .strip_prefix("Looking up this server once (no tool name) returns all ")
            .and_then(|rest| rest.strip_suffix(" tool schemas; do not look up each tool."))
            .unwrap_or_else(|| panic!("unexpected schema lookup line: {lookup}"))
            .parse()
            .unwrap();
        assert_eq!(count, Server::tool_router().list_all().len());
    }

    /// Only `doc_edit` waits for the path lock. Both read-only tools still return.
    #[test]
    fn read_only_annotations_do_not_queue_and_write_annotations_do() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.txt");
        assert!(path.is_absolute());
        assert!(!path.exists());

        runtime().block_on(async {
            let server = server();
            let open_error =
                ErrorChain::new(&server.fingerpost.open(&path).unwrap_err()).to_string();
            assert!(
                open_error.contains("cannot open file '"),
                "{open_error}",
            );

            // `list_tools` returns this router's tools. Building the `RequestContext` it also
            // takes needs a `Peer`, and `Peer::new` is not public.
            let tools = Server::tool_router().list_all();
            let names = tools
                .iter()
                .map(|tool| tool.name.clone().into_owned())
                .collect::<BTreeSet<_>>();
            assert_eq!(names, TOOL_NAMES.map(str::to_owned).into());

            let held = lock(&server, &path).await;
            let mut calls = Vec::new();
            for tool in &tools {
                let read_only = tool
                    .annotations
                    .as_ref()
                    .and_then(|annotations| annotations.read_only_hint)
                    .unwrap_or_else(|| panic!("{} has no read_only_hint", tool.name));
                let (tx, rx) = mpsc::channel();
                let called = Arc::clone(&server);
                let tool_path = path.clone();
                let tool_name = tool.name.clone().into_owned();
                tokio::spawn(async move {
                    let result = call_tool(&called, &tool_name, tool_path).await;
                    tx.send(result).unwrap();
                });
                calls.push((tool.name.clone().into_owned(), read_only, rx));
            }
            let queued: Vec<&str> = calls
                .iter()
                .filter(|(_, read_only, _)| !read_only)
                .map(|(name, _, _)| name.as_str())
                .collect();
            assert_eq!(queued, ["doc_edit"], "only edit queues by path");

            for (name, read_only, rx) in &calls {
                if *read_only {
                    let result = rx.recv().unwrap_or_else(|_| {
                        panic!("{name} is annotated read-only but did not return while the path queue was held")
                    });
                    assert_call_error(&result, &open_error);
                }
            }

            for (name, read_only, rx) in &calls {
                if *read_only {
                    continue;
                }
                assert!(
                    wait_until(|| crate::locks::tests::place_count(&server.path_locks, held.lock_key()) == 2).await,
                    "{name} is annotated as writing but did not queue for the path lock",
                );
                assert!(
                    rx.try_recv().is_err(),
                    "{name} is annotated as writing but returned while the path queue was held",
                );
            }

            drop(held);

            for (name, read_only, rx) in &calls {
                if *read_only {
                    continue;
                }
                let result = rx.recv().unwrap_or_else(|_| {
                    panic!("{name} did not return after the path queue was released")
                });
                assert_call_error(&result, &open_error);
            }
        });
    }
}
