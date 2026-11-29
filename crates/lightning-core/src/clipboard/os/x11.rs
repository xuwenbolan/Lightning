//! The X11 CLIPBOARD selection (also what Wayland sessions expose through XWayland).
//!
//! arboard reads the text; a connection of our own asks the owner for its TARGETS first, to
//! see the password-manager hint, and listens for XFixes owner changes as the change counter.

use super::too_large;
use crate::clipboard::Snapshot;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, WindowClass};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};

/// How long the owner of the clipboard gets to list what it holds.
const TARGETS_TIMEOUT: Duration = Duration::from_millis(250);

pub(super) struct Reader {
    text: arboard::Clipboard,
    probe: Probe,
}

impl Reader {
    /// Both or nothing: without the probe a secret could not be told from a copy.
    pub(super) fn open() -> Option<Self> {
        let probe = Probe::open().ok()?;
        let text = arboard::Clipboard::new().ok()?;
        Some(Self { text, probe })
    }

    pub(super) fn change_count(&mut self) -> Option<u64> {
        self.probe.pump().ok()?;
        self.probe.owner_changes
    }

    pub(super) fn read(&mut self) -> Option<Snapshot> {
        let before = self.probe.pump().ok()?;
        let targets = match self.probe.targets() {
            Ok(Targets::NoOwner) => return Some(Snapshot::Empty),
            Ok(Targets::Listed(targets)) => targets,
            // No answer, or the owner would not say: unknown, so not recorded this time.
            Ok(Targets::Unknown) => return Some(Snapshot::Unavailable),
            Err(_) => return None,
        };
        let atoms = &self.probe.atoms;
        if targets.contains(&atoms.password_hint) {
            return Some(Snapshot::Concealed);
        }
        if !targets.iter().any(|t| atoms.text.contains(t)) {
            return Some(Snapshot::NotText);
        }
        let snapshot = match self.text.get_text() {
            Ok(text) if too_large(text.len()) => Snapshot::TooLarge,
            Ok(text) => Snapshot::Text(text),
            Err(arboard::Error::ContentNotAvailable) => Snapshot::NotText,
            Err(_) => Snapshot::Unavailable,
        };
        if self.probe.pump().ok()? != before {
            // Replaced while we looked: the hint and the text may not belong together.
            return Some(Snapshot::Unavailable);
        }
        Some(snapshot)
    }
}

enum Targets {
    NoOwner,
    Listed(Vec<Atom>),
    Unknown,
}

struct Atoms {
    clipboard: Atom,
    targets: Atom,
    /// Where the owner puts its answer, on our window.
    reply: Atom,
    password_hint: Atom,
    /// Targets that mean "this is text".
    text: [Atom; 5],
}

struct Probe {
    conn: RustConnection,
    root: u32,
    /// Where requests are answered; replaced after a request timed out.
    window: u32,
    atoms: Atoms,
    /// Owner changes seen through XFixes; `None` when the server lacks the extension.
    owner_changes: Option<u64>,
}

impl Probe {
    fn open() -> Result<Self, Box<dyn std::error::Error>> {
        let (conn, screen) = RustConnection::connect(None)?;
        let root = conn.setup().roots.get(screen).ok_or("no X screen")?.root;
        let window = request_window(&conn, root)?;
        let atom = |name: &[u8]| -> Result<Atom, ReplyError> {
            Ok(conn.intern_atom(false, name)?.reply()?.atom)
        };
        let atoms = Atoms {
            clipboard: atom(b"CLIPBOARD")?,
            targets: atom(b"TARGETS")?,
            reply: atom(b"LIGHTNING_TARGETS")?,
            password_hint: atom(b"x-kde-passwordManagerHint")?,
            text: [
                atom(b"UTF8_STRING")?,
                AtomEnum::STRING.into(),
                atom(b"TEXT")?,
                atom(b"text/plain;charset=utf-8")?,
                atom(b"text/plain")?,
            ],
        };
        let owner_changes = conn
            .xfixes_query_version(5, 0)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .and_then(|_| watch_owner(&conn, window, atoms.clipboard).ok())
            .map(|_| 0);
        conn.flush()?;
        Ok(Self {
            conn,
            root,
            window,
            atoms,
            owner_changes,
        })
    }

    /// Ask on a new window from now on. An owner that answers a request we gave up on answers
    /// to the old window, so its late (and by then possibly wrong) list of targets is never
    /// taken for the answer to a later request.
    fn renew_window(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let window = request_window(&self.conn, self.root)?;
        if self.owner_changes.is_some() {
            watch_owner(&self.conn, window, self.atoms.clipboard)?;
        }
        self.conn.destroy_window(self.window)?;
        self.window = window;
        self.conn.flush()?;
        Ok(())
    }

    /// Take the events that have arrived; returns the owner-change count.
    fn pump(&mut self) -> Result<Option<u64>, ReplyError> {
        while let Some(event) = self.conn.poll_for_event()? {
            self.note(&event);
        }
        Ok(self.owner_changes)
    }

    fn note(&mut self, event: &Event) {
        if let (Event::XfixesSelectionNotify(_), Some(n)) = (event, self.owner_changes.as_mut()) {
            *n += 1;
        }
    }

    /// Ask the owner of CLIPBOARD what it holds.
    fn targets(&mut self) -> Result<Targets, ReplyError> {
        let owner = self
            .conn
            .get_selection_owner(self.atoms.clipboard)?
            .reply()?
            .owner;
        if owner == NONE {
            return Ok(Targets::NoOwner);
        }
        self.conn.delete_property(self.window, self.atoms.reply)?;
        self.conn.convert_selection(
            self.window,
            self.atoms.clipboard,
            self.atoms.targets,
            self.atoms.reply,
            CURRENT_TIME,
        )?;
        self.conn.flush()?;
        let deadline = Instant::now() + TARGETS_TIMEOUT;
        loop {
            let Some(event) = self.conn.poll_for_event()? else {
                if Instant::now() >= deadline {
                    if self.renew_window().is_err() {
                        // Without a fresh window a late answer could be misread: start over
                        // with a new connection.
                        return Err(ReplyError::ConnectionError(
                            x11rb::errors::ConnectionError::UnknownError,
                        ));
                    }
                    return Ok(Targets::Unknown);
                }
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            match event {
                Event::SelectionNotify(answer)
                    if answer.requestor == self.window
                        && answer.selection == self.atoms.clipboard
                        && answer.target == self.atoms.targets =>
                {
                    if answer.property == NONE {
                        return Ok(Targets::Unknown);
                    }
                    let reply = self
                        .conn
                        .get_property(true, self.window, self.atoms.reply, AtomEnum::ATOM, 0, 1024)?
                        .reply()?;
                    let atoms = reply.value32().map(Iterator::collect).unwrap_or_default();
                    return Ok(Targets::Listed(atoms));
                }
                other => self.note(&other),
            }
        }
    }
}

/// An unmapped 1x1 window for selection requests to be answered on.
fn request_window(conn: &RustConnection, root: u32) -> Result<u32, Box<dyn std::error::Error>> {
    let window = conn.generate_id()?;
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::COPY_FROM_PARENT,
        COPY_FROM_PARENT,
        &CreateWindowAux::new(),
    )?;
    Ok(window)
}

/// XFixes: an event on `window` whenever the clipboard gets a new owner.
fn watch_owner(
    conn: &RustConnection,
    window: u32,
    clipboard: Atom,
) -> Result<(), x11rb::errors::ConnectionError> {
    conn.xfixes_select_selection_input(
        window,
        clipboard,
        SelectionEventMask::SET_SELECTION_OWNER
            | SelectionEventMask::SELECTION_WINDOW_DESTROY
            | SelectionEventMask::SELECTION_CLIENT_CLOSE,
    )?;
    Ok(())
}
