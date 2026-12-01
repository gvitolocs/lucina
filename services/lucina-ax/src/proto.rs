//! The socket: an app listens on `/run/lucina/ax/<pid>.sock`, lucina-devd connects, sends one JSON line and reads one back.
//! `{"op":"tree"}`, `{"op":"act","id":"<16 hex>","action":"click","value":…,"version":"…"}`,
//! `{"op":"act_batch","steps":[…],"version":"…"}`, `{"op":"find","query":"…"}`,
//! `{"op":"scroll_until","id":"…","query":"…"}`; see docs/research/juno-ax.md for the replies.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::rules::MAX_REPLY_BYTES;

pub const DIR: &str = "/run/lucina/ax";
/// A request is a line; nothing Lucina sends is longer.
const MAX_REQUEST: u64 = 64 * 1024;
/// At most this many actions in one `act_batch`: a batch costs one pass each and answers with one tree.
pub const MAX_BATCH_STEPS: usize = 32;
/// At most this many matches one `find` answers with.
pub const MAX_FIND_MATCHES: usize = 64;
/// At most this many scrolls one `scroll_until` asks for.
pub const MAX_SCROLL_STEPS: u32 = 40;

/// One step of an `act_batch`: the same thing as an `act`, without its own round trip.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct BatchStep {
    /// The node id (16 hex digits). `node` is the same, as stage F's Servo socket names it.
    #[serde(alias = "node")]
    pub id: String,
    pub action: String,
    #[serde(default)]
    pub value: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Tree,
    Act {
        /// The node id (16 hex digits). `node` is the same, as stage F's Servo socket names it.
        #[serde(alias = "node")]
        id: String,
        action: String,
        #[serde(default)]
        value: Option<String>,
        version: String,
        /// Who asks; only `lucina` today. Kept for the audit.
        #[serde(default)]
        source: Option<String>,
    },
    /// Several actions in one round trip, run in order and stopped at the first one this app would refuse. The reply is the
    /// tree after the last step that ran, with `completed_steps` and `stopped_at` beside it.
    ActBatch {
        steps: Vec<BatchStep>,
        version: String,
        #[serde(default)]
        source: Option<String>,
    },
    /// Search this app's own tree by name or value. The answer is the matches, not the tree: a row scrolled out of view is
    /// found this way, and its id is what `act` wants.
    Find {
        query: String,
        #[serde(default)]
        role: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
    },
    /// Scroll the node `id` until a node matches `query`, or the steps run out. The answer is the tree where it stopped.
    ScrollUntil {
        /// The scrollable node: a list, a page, anything that takes scroll_down and scroll_up.
        #[serde(alias = "node")]
        id: String,
        query: String,
        #[serde(default)]
        role: Option<String>,
        /// `down` (default) or `up`.
        #[serde(default)]
        direction: Option<String>,
        #[serde(default)]
        max_steps: Option<u32>,
    },
    /// An app intent (stage C, docs/research/juno-intents.md): `call` is a `lucina_intents::spec::Call`, the reply its `Reply`.
    /// It may come after frames have run, through [`Server::take_request`] and [`Waiting::reply`].
    Intent {
        call: Value,
    },
    /// Track B (docs/research/juno-ai-native.md): the parameters an app keeps in RAM. `prefix` narrows the list to a
    /// namespace (`"wm"`, `"viewer.image"`); none means every parameter the app offers.
    Params {
        #[serde(default)]
        prefix: Option<String>,
    },
    /// The values of these parameters. A private one comes back marked, never open.
    ParamGet {
        names: Vec<String>,
    },
    /// One write. `value` is JSON of the shape that parameter declares, `version` the one it was read at, `cap` the
    /// caller's capability, and `decided` whether the owner has agreed to a destructive one.
    ParamSet {
        name: String,
        value: Value,
        version: String,
        cap: Value,
        #[serde(default)]
        decided: bool,
    },
    /// Several writes as one act: either every one of them passes and all are applied, or none is and nothing is owed an undo.
    ParamSetMany {
        writes: Vec<ParamWrite>,
        version: String,
        cap: Value,
        #[serde(default)]
        decided: bool,
    },
    /// These parameters, and each change to them as it happens. The app answers on the same request it was given, which is
    /// why one that cannot answer between frames refuses this rather than going quiet.
    ParamWatch {
        names: Vec<String>,
    },
}

/// One write of a [`Request::ParamSetMany`]: the pair [`Request::ParamSet`] carries, so that a batch of one and a batch of
/// five are spelled the same way.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParamWrite {
    pub name: String,
    pub value: Value,
}

/// The reply to `find`: the matches, in tree order, as `Snapshot::find` gives them.
pub fn found(app: &str, pid: u32, version: &str, truncated: bool, matches: Vec<Value>) -> Value {
    json!({
        "ok": true,
        "app": app,
        "pid": pid,
        "version": version,
        "truncated": truncated,
        "matched": matches.len(),
        "matches": matches,
    })
}

/// The reply to a refused request. A batch that stopped part way says what ran before it stopped.
pub fn stopped(
    error: &str,
    why: &str,
    tree: Option<Value>,
    completed: &[Value],
    at: usize,
) -> Value {
    let mut v = refusal(error, why, tree);
    v["completed_steps"] = json!(completed);
    v["stopped_at"] = json!(at);
    v
}

pub fn socket_path(pid: u32) -> PathBuf {
    Path::new(DIR).join(format!("{pid}.sock"))
}

/// A refusal reply; `tree` is the tree now, sent with it so that she need not ask again.
pub fn refusal(error: &str, why: &str, tree: Option<Value>) -> Value {
    let mut v = match tree {
        Some(Value::Object(m)) => Value::Object(m),
        _ => json!({}),
    };
    v["ok"] = json!(false);
    v["error"] = json!(error);
    v["why"] = json!(why);
    v
}

/// The listening side, in the app.
pub struct Server {
    listener: UnixListener,
    path: PathBuf,
}

impl Server {
    /// Listens on this process's socket. `Ok(None)` when there is no `/run/lucina` (tests, a host build): no tree, no cost.
    pub fn bind() -> std::io::Result<Option<Server>> {
        if !Path::new("/run/lucina").is_dir() {
            return Ok(None);
        }
        Server::bind_at(&socket_path(std::process::id())).map(Some)
    }

    pub fn bind_at(path: &Path) -> std::io::Result<Server> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Server {
            listener,
            path: path.to_owned(),
        })
    }

    /// For the app's `poll`: readable when someone connects.
    pub fn fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }

    /// Answers whoever is waiting, one request each, and returns how many. `answer` runs on the app's own thread, between passes.
    pub fn pump(&mut self, mut answer: impl FnMut(Result<Request, String>) -> Value) -> usize {
        let mut n = 0;
        while let Some((waiting, request)) = self.take_request() {
            n += 1;
            waiting.reply(&answer(request));
        }
        n
    }

    /// The next request, if someone is waiting, and where its reply goes: for an app that must run frames before it can
    /// answer (egui), so that the server is not borrowed meanwhile.
    pub fn take_request(&mut self) -> Option<(Waiting, Result<Request, String>)> {
        loop {
            let (stream, _) = self.listener.accept().ok()?;
            match read_request(&stream) {
                Ok(request) => return Some((Waiting { stream }, request)),
                // A client that hung up or sent nothing in time: the next one.
                Err(_) => continue,
            }
        }
    }
}

/// A request read, its reply not sent yet.
pub struct Waiting {
    stream: UnixStream,
}

impl Waiting {
    pub fn reply(self, reply: &Value) {
        let mut bytes = serde_json::to_vec(reply).unwrap_or_default();
        if bytes.len() as u64 > MAX_REPLY_BYTES {
            bytes = serde_json::to_vec(&refusal(
                "too_big",
                "the tree is larger than a reply may be",
                None,
            ))
            .unwrap_or_default();
        }
        bytes.push(b'\n');
        let _ = (&self.stream).write_all(&bytes);
    }
}

fn read_request(stream: &UnixStream) -> std::io::Result<Result<Request, String>> {
    stream.set_nonblocking(false)?;
    // devd writes its line at once; an app never waits long on a client that does not.
    stream.set_read_timeout(Some(Duration::from_millis(300)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut line = String::new();
    BufReader::new(stream.take(MAX_REQUEST)).read_line(&mut line)?;
    Ok(serde_json::from_str::<Request>(line.trim()).map_err(|e| format!("bad request: {e}")))
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The asking side, in lucina-devd: one request, one reply.
pub fn request(path: &Path, req: &Value, timeout: Duration) -> std::io::Result<Value> {
    let stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let mut line = serde_json::to_vec(req)?;
    line.push(b'\n');
    (&stream).write_all(&line)?;
    let mut reply = String::new();
    BufReader::new((&stream).take(MAX_REPLY_BYTES + 2)).read_line(&mut reply)?;
    serde_json::from_str(reply.trim())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Request, String> {
        serde_json::from_str::<Request>(line).map_err(|e| e.to_string())
    }

    /// What devd sends today, unchanged by the parameter ops: a request that used to parse must go on parsing, or the
    /// socket breaks for every app already written.
    #[test]
    fn the_three_requests_that_came_before_still_parse() {
        assert_eq!(parse(r#"{"op":"tree"}"#), Ok(Request::Tree));
        assert_eq!(
            parse(r#"{"op":"act","id":"0000000000000001","action":"click","version":"7"}"#),
            Ok(Request::Act {
                id: "0000000000000001".to_owned(),
                action: "click".to_owned(),
                value: None,
                version: "7".to_owned(),
                source: None,
            })
        );
        assert_eq!(
            parse(r#"{"op":"intent","call":{"a":1}}"#),
            Ok(Request::Intent {
                call: json!({"a": 1})
            })
        );
    }

    /// The two tracks ride one enum: a batch, a search and a scroll are asked for beside the parameter ops, and neither
    /// side's field names leak into the other's request.
    #[test]
    fn the_tree_and_parameter_requests_share_the_enum() {
        assert_eq!(
            parse(
                r#"{"op":"act_batch","steps":[{"id":"0000000000000001","action":"click"},{"node":"0000000000000002","action":"set_value","value":"hi"}],"version":"7","source":"lucina"}"#
            ),
            Ok(Request::ActBatch {
                steps: vec![
                    BatchStep {
                        id: "0000000000000001".to_owned(),
                        action: "click".to_owned(),
                        value: None,
                    },
                    BatchStep {
                        id: "0000000000000002".to_owned(),
                        action: "set_value".to_owned(),
                        value: Some("hi".to_owned()),
                    },
                ],
                version: "7".to_owned(),
                source: Some("lucina".to_owned()),
            })
        );
        assert_eq!(
            parse(r#"{"op":"find","query":"boulder","role":"list_item","limit":5}"#),
            Ok(Request::Find {
                query: "boulder".to_owned(),
                role: Some("list_item".to_owned()),
                limit: Some(5),
            })
        );
        assert_eq!(
            parse(
                r#"{"op":"scroll_until","id":"0000000000000003","query":"end","direction":"up","max_steps":9}"#
            ),
            Ok(Request::ScrollUntil {
                id: "0000000000000003".to_owned(),
                query: "end".to_owned(),
                role: None,
                direction: Some("up".to_owned()),
                max_steps: Some(9),
            })
        );
        // A batch step takes no version and no parameter field; a parameter write takes no node id.
        assert!(
            parse(r#"{"op":"act_batch","steps":[{"id":"1","action":"click","version":"7"}]} "#)
                .is_err()
        );
        assert!(parse(
            r#"{"op":"param_set_many","writes":[{"id":"1","value":1}],"version":"7","cap":null}"#
        )
        .is_err());
    }

    #[test]
    fn the_parameter_requests_parse() {
        assert_eq!(
            parse(r#"{"op":"params"}"#),
            Ok(Request::Params { prefix: None })
        );
        assert_eq!(
            parse(r#"{"op":"params","prefix":"wm"}"#),
            Ok(Request::Params {
                prefix: Some("wm".to_owned())
            })
        );
        assert_eq!(
            parse(r#"{"op":"param_get","names":["wm.tile.ratio","theme.scale"]}"#),
            Ok(Request::ParamGet {
                names: vec!["wm.tile.ratio".to_owned(), "theme.scale".to_owned()],
            })
        );
        assert_eq!(
            parse(
                r#"{"op":"param_set","name":"wm.tile.ratio","value":0.55,"version":"7","cap":{"prefixes":["wm"]}}"#
            ),
            Ok(Request::ParamSet {
                name: "wm.tile.ratio".to_owned(),
                value: json!(0.55),
                version: "7".to_owned(),
                cap: json!({"prefixes": ["wm"]}),
                decided: false,
            })
        );
        assert_eq!(
            parse(
                r#"{"op":"param_set_many","writes":[{"name":"a","value":1},{"name":"b","value":"x"}],"version":"7","cap":null,"decided":true}"#
            ),
            Ok(Request::ParamSetMany {
                writes: vec![
                    ParamWrite {
                        name: "a".to_owned(),
                        value: json!(1)
                    },
                    ParamWrite {
                        name: "b".to_owned(),
                        value: json!("x")
                    },
                ],
                version: "7".to_owned(),
                cap: Value::Null,
                decided: true,
            })
        );
        assert_eq!(
            parse(r#"{"op":"param_watch","names":["viewer.image.zoom"]}"#),
            Ok(Request::ParamWatch {
                names: vec!["viewer.image.zoom".to_owned()],
            })
        );
    }

    /// A write is only decided when someone says so, and a request carries no field the reader did not agree to.
    #[test]
    fn decided_is_opt_in_and_an_unknown_field_is_refused() {
        let set = r#"{"op":"param_set","name":"x","value":1,"version":"7","cap":null}"#;
        assert_eq!(
            parse(set).map(|r| matches!(r, Request::ParamSet { decided: false, .. })),
            Ok(true)
        );
        assert!(parse(&set.replace("\"value\":1", "\"value\":1,\"decided\":true")).is_ok());
        for bad in [
            r#"{"op":"param_set","name":"x","value":1,"version":"7"}"#,
            r#"{"op":"param_get","names":[],"extra":1}"#,
            r#"{"op":"param_set_many","writes":[{"name":"a","value":1,"unit":"px"}],"version":"7","cap":null}"#,
            r#"{"op":"param"}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad} should be refused");
        }
    }
}
