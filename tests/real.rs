//! The real helia, for the tests that go through its boundary: `helia daemon` on a
//! project in a temporary directory, on that project's own socket, and a small HTTP
//! server in the test for what the daemon fetches. A test without `helia` on PATH skips
//! (`EDOM_REQUIRE=helia` makes that a failure). The `helia` must have the daemon methods
//! this package uses (`meta.edit`, `config.get`, `ref.fetch_pdf`, `entries.list` with
//! `fields`): helianthus from the `edom-thin` branch on.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use edom_api::host::Host;
use edom_core::Editor;
use edom_helia::prelude::*;

/// The `helia` program on PATH, or a skip and `None`.
pub(crate) fn helia() -> Option<PathBuf> {
    edom_test_support::tool("helia", "helia")
}

/// A notes project in a temporary directory, removed when dropped.
pub(crate) struct Notes {
    pub root: PathBuf,
}

impl Notes {
    /// A project whose `helia.toml` is `[project]` with the id prefix `me`, author Ada,
    /// assets in `assets/`, references in `entries/refs/` with their PDFs in
    /// `assets/pdfs/`.
    pub(crate) fn new(name: &str) -> Notes {
        // Short: a Unix socket's path has to fit in about 104 bytes.
        let root = std::env::temp_dir().join(format!("ehr-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("entries")).unwrap();
        std::fs::write(
            root.join("helia.toml"),
            "[project]\nid-prefix = \"me\"\ndefault-visibility = \"public\"\nauthor = \"Ada\"\n\
             assets = [\"assets\"]\n\n[references]\ndir = \"refs\"\npdf-dir = \"pdfs\"\n",
        )
        .unwrap();
        Notes {
            root: root.canonicalize().unwrap(),
        }
    }

    pub(crate) fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    pub(crate) fn socket(&self) -> PathBuf {
        self.root.join(".helia").join("daemon.sock")
    }

    /// An editor with the owner's keys and evil, these notes its default project and
    /// trusted, and `helia` the program it runs.
    pub(crate) fn editor(&self, helia: &Path) -> Editor {
        let mut ed = crate::helia::owner_editor();
        ed.set_evil(true);
        ed.api().set_helia_default_root(Some(self.root.clone()));
        ed.package_set(
            "edom-helia",
            "executable",
            edom_protocol::Value::Str(helia.to_string_lossy().into_owned()),
        )
        .unwrap();
        ed.trust_directory(&self.root, false).unwrap();
        ed
    }
}

impl Drop for Notes {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// `helia daemon` on a project's socket, with `env` for what it fetches; killed when
/// dropped.
pub(crate) struct Daemon(Child);

impl Daemon {
    pub(crate) fn start(helia: &Path, notes: &Notes, env: &[(&str, String)]) -> Daemon {
        let mut command = Command::new(helia);
        command
            .args(["daemon", "--socket"])
            .arg(notes.socket())
            .current_dir(&notes.root)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, v) in env {
            command.env(k, v);
        }
        let daemon = Daemon(command.spawn().unwrap());
        wait_for_socket(&notes.socket());
        daemon
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Wait until something listens at `socket`.
pub(crate) fn wait_for_socket(socket: &Path) {
    let started = Instant::now();
    while std::os::unix::net::UnixStream::connect(socket).is_err() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the daemon did not start"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

type Routes = Arc<Mutex<HashMap<String, (u16, &'static str, Vec<u8>)>>>;

/// An HTTP server in the test: each path answers as routed, any other 404; the paths
/// asked for are kept.
pub(crate) struct Http {
    pub base: String,
    routes: Routes,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Http {
    pub(crate) fn start() -> Http {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes: Routes = Arc::default();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let (r, s) = (routes.clone(), seen.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                        break;
                    }
                    if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                s.lock().unwrap().push(path.clone());
                let (status, kind, body) = r.lock().unwrap().get(&path).cloned().unwrap_or((
                    404,
                    "text/plain",
                    b"not here".to_vec(),
                ));
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        Http { base, routes, seen }
    }

    pub(crate) fn route(&self, path: &str, kind: &'static str, body: &[u8]) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_owned(), (200, kind, body.to_vec()));
    }

    pub(crate) fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    /// The environment that points every service helia's reference fetching asks at
    /// this server, and lets helia reach it.
    pub(crate) fn env(&self) -> Vec<(&'static str, String)> {
        let b = &self.base;
        vec![
            ("HELIA_ARXIV_API", format!("{b}/arxiv/api/query")),
            ("HELIA_ARXIV_PDF", format!("{b}/arxiv/pdf")),
            ("HELIA_CROSSREF_API", format!("{b}/crossref")),
            ("HELIA_DOI_RESOLVER", format!("{b}/doi")),
            ("HELIA_UNPAYWALL_API", format!("{b}/unpaywall/v2")),
            ("HELIA_S2_API", format!("{b}/s2")),
            ("HELIA_OPENALEX_API", format!("{b}/openalex")),
            ("HELIA_DBLP", format!("{b}/dblp")),
            ("HELIA_PLDB_API", format!("{b}/pldb")),
            // helia reaches nothing on this machine but this server (a test's
            // allowance; nothing else sets it).
            (
                "HELIA_TEST_LOOPBACK_ALLOW",
                b.trim_start_matches("http://").to_owned(),
            ),
        ]
    }
}
