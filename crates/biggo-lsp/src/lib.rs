//! A language server: an editor sends it the text of open files over standard input and gets
//! back errors as the user types, what stands under the cursor and where it is declared and
//! used, the names that can be written there, and formatting. It speaks the Language Server
//! Protocol.

mod calls;
mod completion;
mod document;
mod hints;
mod messages;
mod names;
mod outline;
mod workspace;

use std::collections::VecDeque;
use std::io::{self, BufRead, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc;

use biggo_syntax::Span;
use serde_json::{Value, json};

use completion::{BUILTIN, items, whole_at};
use document::{Document, file_path};
use messages::{Incoming, read_messages, write_message};
use workspace::Workspace;

/// What the reference says of a built-in function: a row of one of its tables.
pub struct Entry {
    /// The ways to call it, and those of the functions that the row describes with it, as in
    /// `trim(s, chars)`.
    pub forms: Vec<String>,
    /// What it takes, gives and does, in Markdown.
    pub meaning: String,
}

impl Entry {
    fn markdown(&self) -> String {
        format!(
            "```biggo\n{}\n```\n\n{}",
            self.forms.join("\n"),
            self.meaning
        )
    }
}

/// Finds a built-in function in the reference: there is an entry for each of its meanings.
pub type Reference = fn(&str) -> Vec<Entry>;

struct Server<W> {
    output: W,
    reference: Reference,
    workspace: Workspace,
    /// The open files that have to be analyzed again, and whether the editor hears the result
    /// even if it is the one it knows.
    stale: Vec<(String, bool)>,
}

impl<W: Write> Server<W> {
    fn respond(&mut self, id: &Value, result: Value) -> io::Result<()> {
        write_message(
            &mut self.output,
            &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        )
    }

    /// Takes the text of a file, or with none closes it. Nothing is analyzed yet: the editor may
    /// have sent a newer text already.
    fn update(&mut self, uri: &str, text: Option<String>) -> io::Result<()> {
        match text {
            Some(text) => {
                let documents = &mut self.workspace.documents;
                documents.insert(uri.to_string(), Document::new(text));
                self.stale.retain(|(stale, _)| stale != uri);
                self.stale.push((uri.to_string(), true));
            }
            None => {
                self.workspace.documents.remove(uri);
                self.publish(uri, &[])?;
            }
        }
        // What this file says has a say in whether those that import it are right.
        let file = self.workspace.file_of(uri);
        self.analyze_again(|workspace, document| {
            let mut imports = document.imports();
            imports.any(|(path, _)| workspace.file(path) == file)
        });
        Ok(())
    }

    /// Has the open files analyzed again for which `changed` says that something that they
    /// depend on is another.
    fn analyze_again(&mut self, changed: impl Fn(&Workspace, &Document) -> bool) {
        for (uri, document) in &self.workspace.documents {
            let known = self.stale.iter().any(|(stale, _)| stale == uri);
            if !known && changed(&self.workspace, document) {
                self.stale.push((uri.clone(), false));
            }
        }
    }

    /// Analyzes the files that have changed since they were analyzed, and tells the editor
    /// their errors.
    fn settle(&mut self) -> io::Result<()> {
        // Nobody says when a file changes that is not open.
        self.workspace.look_again();
        self.analyze_again(|_, document| document.is_outdated());
        for (uri, always) in std::mem::take(&mut self.stale) {
            let session = self.workspace.session(file_path(&uri).as_deref());
            let Some(document) = self.workspace.documents.get_mut(&uri) else {
                continue;
            };
            let known = std::mem::take(&mut document.diagnostics);
            // A mistake of biggo itself must not take the open files with it.
            let analyzed = catch_unwind(AssertUnwindSafe(|| document.analyze(session)));
            if analyzed.is_err() || (!always && document.diagnostics == known) {
                continue;
            }
            let diagnostics = document.diagnostics.iter().map(|diagnostic| {
                json!({
                    "range": document.text.range(diagnostic.span),
                    "severity": 1,
                    "source": "biggo",
                    "message": diagnostic.message,
                })
            });
            let diagnostics: Vec<Value> = diagnostics.collect();
            self.publish(&uri, &diagnostics)?;
        }
        Ok(())
    }

    fn publish(&mut self, uri: &str, diagnostics: &[Value]) -> io::Result<()> {
        let params = json!({ "uri": uri, "diagnostics": diagnostics });
        let method = "textDocument/publishDiagnostics";
        write_message(
            &mut self.output,
            &json!({ "jsonrpc": "2.0", "method": method, "params": params }),
        )
    }

    /// Adds what the reference says to `item`, a name that was offered, if it is that of a
    /// built-in function.
    fn resolve(&self, item: &Value) -> Value {
        let mut item = item.clone();
        let label = item["label"].as_str().filter(|_| item["data"] == BUILTIN);
        let entries = label.map(self.reference).unwrap_or_default();
        if !entries.is_empty() {
            let texts: Vec<String> = entries.iter().map(Entry::markdown).collect();
            let text = texts.join("\n\n---\n\n");
            item["documentation"] = json!({ "kind": "markdown", "value": text });
        }
        item
    }

    /// The names that can be written at the cursor; none where the text around it cannot be
    /// analyzed. The editor keeps those that match what is typed so far.
    fn completion(&self, params: &Value) -> Value {
        let found = || {
            let (uri, document) = self.workspace.document(params)?;
            let cursor = document.text.offset(params.get("position")?)?;
            // A `<` before the cursor compares two values, or else opens the argument of a
            // type.
            [false, true].into_iter().find_map(|in_type| {
                let (text, cursor) = whole_at(&document.text, cursor, in_type)?;
                let mut session = self.workspace.session(file_path(uri).as_deref());
                session.names_at(&text, cursor)
            })
        };
        json!(found().map_or(Vec::new(), |found| items(&found)))
    }

    /// The edit that replaces a file with its formatted text; none if it has syntax errors.
    fn formatting(&self, params: &Value) -> Value {
        let edits = || {
            let (_, document) = self.workspace.document(params)?;
            let formatted = biggo_fmt::format(&document.text).ok()?;
            if formatted == *document.text {
                return Some(json!([]));
            }
            let whole = Span::new(0, document.text.len() as u32);
            Some(json!([{ "range": document.text.range(whole), "newText": formatted }]))
        };
        edits().unwrap_or(Value::Null)
    }

    /// What the file declares.
    fn symbols(&self, params: &Value) -> Option<Value> {
        let (_, document) = self.workspace.document(params)?;
        Some(json!(outline::outline(&document.text)))
    }

    /// What the stages of the pipelines give that stand in a part of the file.
    fn hints(&self, params: &Value) -> Option<Value> {
        let (uri, document) = self.workspace.document(params)?;
        let at = |place: &str| document.text.offset(params.get("range")?.get(place)?);
        let end = at("end").unwrap_or(document.text.len() as u32);
        let range = Span::new(at("start").unwrap_or(0), end);
        let index = self.workspace.index(uri, document);
        Some(json!(hints::hints(&document.text, index, range)))
    }

    /// Notes the folders that the editor shows when it starts.
    fn open_folders(&mut self, params: &Value) {
        let folders = params["workspaceFolders"].as_array();
        let uris: Vec<&Value> = match folders {
            Some(folders) => folders.iter().map(|folder| &folder["uri"]).collect(),
            None => vec![&params["rootUri"]],
        };
        self.workspace.folders = paths(uris);
    }

    /// Takes the folders that the editor shows from now on, and those that it no longer does.
    fn change_folders(&mut self, event: &Value) {
        let uris = |which: &str| {
            let folders = event[which].as_array().into_iter().flatten();
            paths(folders.map(|folder| &folder["uri"]))
        };
        let (gone, new) = (uris("removed"), uris("added"));
        let folders = &mut self.workspace.folders;
        folders.retain(|folder| !gone.contains(folder));
        folders.extend(new);
    }

    /// Answers a request that can fail for a reason that the user should read.
    fn respond_or_refuse(&mut self, id: &Value, result: Result<Value, String>) -> io::Result<()> {
        match result {
            Ok(result) => self.respond(id, result),
            Err(message) => self.refuse(id, -32803, &message),
        }
    }

    fn refuse(&mut self, id: &Value, code: i32, message: &str) -> io::Result<()> {
        let error = json!({ "code": code, "message": message });
        write_message(
            &mut self.output,
            &json!({ "jsonrpc": "2.0", "id": id, "error": error }),
        )
    }

    /// Handles one message, and survives a mistake in doing so: the editor goes on with the
    /// next one. Returns false when the editor says to exit.
    fn serve(&mut self, message: &Value) -> io::Result<bool> {
        let handled = catch_unwind(AssertUnwindSafe(|| self.handle(message)));
        handled.unwrap_or_else(|_| {
            if let Some(id) = message.get("id") {
                self.refuse(id, -32603, "biggo made a mistake")?;
            }
            Ok(true)
        })
    }

    fn handle(&mut self, message: &Value) -> io::Result<bool> {
        // An answer is about the texts as they are now.
        if message.get("id").is_some() {
            self.settle()?;
        }
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let params = message.get("params").unwrap_or(&Value::Null);
        let text_of = |pointer: &str| {
            let text = params.pointer(pointer).and_then(Value::as_str);
            text.map(str::to_string)
        };
        match (method, message.get("id")) {
            ("initialize", Some(id)) => {
                self.open_folders(params);
                let capabilities = json!({
                    // The editor sends the whole text on every change.
                    "textDocumentSync": 1,
                    "hoverProvider": true,
                    "completionProvider": { "triggerCharacters": ["."], "resolveProvider": true },
                    "signatureHelpProvider": { "triggerCharacters": ["(", ","] },
                    "definitionProvider": true,
                    "referencesProvider": true,
                    "documentHighlightProvider": true,
                    "renameProvider": { "prepareProvider": true },
                    "documentSymbolProvider": true,
                    "inlayHintProvider": true,
                    "documentFormattingProvider": true,
                    "workspace": {
                        "workspaceFolders": { "supported": true, "changeNotifications": true },
                    },
                });
                let info = json!({ "name": "biggo", "version": env!("CARGO_PKG_VERSION") });
                self.respond(
                    id,
                    json!({ "capabilities": capabilities, "serverInfo": info }),
                )?;
            }
            ("textDocument/didOpen", _) => {
                if let (Some(uri), Some(text)) =
                    (text_of("/textDocument/uri"), text_of("/textDocument/text"))
                {
                    self.update(&uri, Some(text))?;
                }
            }
            ("textDocument/didChange", _) => {
                let text = text_of("/contentChanges/0/text");
                if let (Some(uri), Some(text)) = (text_of("/textDocument/uri"), text) {
                    self.update(&uri, Some(text))?;
                }
            }
            ("textDocument/didClose", _) => {
                if let Some(uri) = text_of("/textDocument/uri") {
                    self.update(&uri, None)?;
                }
            }
            ("workspace/didChangeWorkspaceFolders", _) => self.change_folders(&params["event"]),
            ("textDocument/hover", Some(id)) => {
                let result = self.workspace.hover(params, self.reference);
                self.respond(id, json!(result))?;
            }
            ("textDocument/signatureHelp", Some(id)) => {
                let result = self.workspace.signature(params, self.reference);
                self.respond(id, json!(result))?;
            }
            ("textDocument/definition", Some(id)) => {
                let result = self.workspace.definition(params);
                self.respond(id, json!(result))?;
            }
            ("textDocument/references", Some(id)) => {
                let result = self.workspace.references(params);
                self.respond(id, json!(result))?;
            }
            ("textDocument/documentHighlight", Some(id)) => {
                let result = self.workspace.highlight(params);
                self.respond(id, json!(result))?;
            }
            ("textDocument/prepareRename", Some(id)) => {
                let result = self.workspace.can_rename(params);
                self.respond_or_refuse(id, result)?;
            }
            ("textDocument/rename", Some(id)) => {
                let result = self.workspace.rename(params);
                self.respond_or_refuse(id, result)?;
            }
            ("textDocument/documentSymbol", Some(id)) => {
                let result = self.symbols(params);
                self.respond(id, json!(result))?;
            }
            ("textDocument/inlayHint", Some(id)) => {
                let result = self.hints(params);
                self.respond(id, json!(result))?;
            }
            ("textDocument/completion", Some(id)) => {
                let result = self.completion(params);
                self.respond(id, result)?;
            }
            ("completionItem/resolve", Some(id)) => {
                let result = self.resolve(params);
                self.respond(id, result)?;
            }
            ("textDocument/formatting", Some(id)) => {
                let result = self.formatting(params);
                self.respond(id, result)?;
            }
            ("shutdown", Some(id)) => self.respond(id, Value::Null)?,
            ("exit", _) => return Ok(false),
            // A request this server does not know must still get an answer.
            (_, Some(id)) => {
                self.refuse(id, -32601, &format!("unknown method `{method}`"))?;
            }
            _ => {}
        }
        Ok(true)
    }
}

/// The paths of the files that `uris` name.
fn paths<'v>(uris: impl IntoIterator<Item = &'v Value>) -> Vec<PathBuf> {
    let paths = uris.into_iter().filter_map(|uri| file_path(uri.as_str()?));
    paths.collect()
}

/// Whether the editor does not want the answer to `request` any more, as when the user has typed
/// on.
fn given_up(request: &Value, later: &VecDeque<Incoming>) -> bool {
    let Some(id) = request.get("id") else {
        return false;
    };
    later.iter().any(|incoming| match incoming {
        Incoming::Message(message) => {
            message["method"] == "$/cancelRequest" && message.pointer("/params/id") == Some(id)
        }
        _ => false,
    })
}

/// Serves an editor until it says to exit or closes the input. When it types faster than the
/// texts can be analyzed, only the last one is.
pub fn serve(
    input: impl BufRead + Send,
    output: impl Write,
    reference: Reference,
) -> io::Result<()> {
    let mut server = Server {
        output,
        reference,
        workspace: Workspace::default(),
        stale: Vec::new(),
    };
    let (sender, messages) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(move || read_messages(input, &sender));
        let mut waiting = VecDeque::new();
        loop {
            waiting.extend(messages.try_iter());
            let incoming = match waiting.pop_front() {
                Some(incoming) => incoming,
                None => {
                    server.settle()?;
                    match messages.recv() {
                        Ok(incoming) => incoming,
                        Err(_) => return Ok(()),
                    }
                }
            };
            let message = match incoming {
                Incoming::Message(message) => message,
                Incoming::Malformed(reason) => {
                    server.refuse(&Value::Null, -32700, &reason)?;
                    continue;
                }
                Incoming::Lost(err) => return Err(err),
            };
            if given_up(&message, &waiting) {
                server.refuse(&message["id"], -32800, "cancelled")?;
            } else if !server.serve(&message)? {
                return Ok(());
            }
        }
    })
}
