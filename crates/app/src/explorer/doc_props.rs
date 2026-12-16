//! The Details view's Title and Subject columns: a document's properties as File Explorer's
//! columns of those names show them. Off by default.
//!
//! The values come from the system's property handlers (Windows' property system: Office
//! documents, PDFs with a handler, pictures, music), which may hang or crash on a damaged file,
//! so they are read in the thumbnail host process ([`crate::thumb_host::doc_props`]) on a
//! background thread. Both columns share one read per file. Only the rows on screen (and a few
//! below them) are asked for, as thumbnails are, and only while one of the columns is shown;
//! Details without them reads nothing. A file read once is not read again until it changes.
//!
//! Folders and online-only cloud files (reading them would download them) show empty cells, as
//! do files on a server (SFTP, WebDAV). Network shares and mapped drives are read: only the
//! visible rows are asked for, as File Explorer does.
//!
//! The columns aren't sortable: a sort would need every file of the folder read first.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use arke_core::Entry;
use arke_core::media_info::DocProps;
use gpui::{Context, SharedString};

use super::{AppEvent, Explorer, ViewMode, spawn_thread};
use crate::prefs::Col;

/// Rows below the ones on screen that are read too, so a slow scroll finds them filled in.
const READ_AHEAD_ROWS: usize = 12;
/// Rows read before the list has been measured (no height yet).
const FIRST_SCREEN_ROWS: usize = 60;
/// Files read between two answers to the window.
const BATCH: usize = 8;

/// One file read: its name, the file as listed, what it has (`None`: nothing set or unreadable).
pub(crate) type Found = (Arc<str>, Option<SystemTime>, u64, Option<DocProps>);

/// A file's Title and Subject as read, with the file as it was listed then.
#[derive(Clone, Debug)]
struct Known {
    title: SharedString,
    subject: SharedString,
    modified: Option<SystemTime>,
    bytes: u64,
}

impl Known {
    /// Still the file `entry` lists.
    fn fits(&self, entry: &Entry) -> bool {
        self.modified == entry.modified && self.bytes == entry.size
    }
}

/// What the Title and Subject columns know of the current folder's files.
#[derive(Default)]
pub(super) struct DocPropsState {
    dir: Option<PathBuf>,
    /// Tells this folder's reads from an earlier folder's.
    token: u64,
    /// Set to stop the reads running now.
    cancel: Arc<AtomicBool>,
    known: HashMap<Arc<str>, Known>,
    /// Asked for, not answered yet.
    pending: HashSet<Arc<str>>,
}

impl DocPropsState {
    /// Another folder: forget everything and stop reading.
    fn reset(&mut self, dir: PathBuf) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        self.dir = Some(dir);
        self.token += 1;
        self.known.clear();
        self.pending.clear();
    }

    /// Nothing wants the values now (columns hidden): stop reading what was asked for. What is
    /// known stays.
    fn stop(&mut self) {
        if !self.pending.is_empty() {
            self.cancel.store(true, Ordering::Relaxed);
            self.pending.clear();
        }
    }

    /// The flag the next reads watch: fresh once the last one was used to stop them.
    fn live_cancel(&mut self) -> Arc<AtomicBool> {
        if self.cancel.load(Ordering::Relaxed) {
            self.cancel = Arc::default();
        }
        Arc::clone(&self.cancel)
    }

    fn of(&self, entry: &Entry) -> Option<&Known> {
        self.known.get(&entry.name).filter(|k| k.fits(entry))
    }

    /// Whether `entry` is a file worth asking about: a local (or network) file, not known, not
    /// asked for already.
    fn missing(&self, entry: &Entry) -> bool {
        !entry.is_dir_like()
            && !entry.is_cloud_placeholder()
            && self.of(entry).is_none()
            && !self.pending.contains(&entry.name)
    }
}

impl Explorer {
    /// The Title column's text for `entry`: its title once read; empty for anything else.
    pub(super) fn doc_title_text(&self, entry: &Entry) -> SharedString {
        self.doc_props
            .of(entry)
            .map_or_else(SharedString::default, |k| k.title.clone())
    }

    /// The Subject column's text for `entry`: its subject once read; empty for anything else.
    pub(super) fn doc_subject_text(&self, entry: &Entry) -> SharedString {
        self.doc_props
            .of(entry)
            .map_or_else(SharedString::default, |k| k.subject.clone())
    }

    /// Before each render: while the Title or Subject column is shown (Details), read the
    /// properties of the files on screen on a background thread.
    pub(super) fn sync_doc_props(&mut self) {
        let shown = (self.col_shown(Col::Title) || self.col_shown(Col::Subject))
            && self.view_mode == ViewMode::Details;
        if self.search.mode || !shown {
            self.doc_props.stop();
            return;
        }
        let Some(model) = &self.model else { return };
        let dir = model.path.clone();
        if self.doc_props.dir.as_deref() != Some(dir.as_path()) {
            self.doc_props.reset(dir.clone());
        }
        // A server's files (SFTP, WebDAV) would be downloaded for it.
        if arke_core::remote::is_remote(&dir) {
            self.doc_props.stop();
            return;
        }
        let Some(view) = self.view() else { return };
        let rows = self.rows_on_screen(&self.scroll);
        let rows = if rows.is_empty() {
            0..FIRST_SCREEN_ROWS
        } else {
            rows.start..rows.end + READ_AHEAD_ROWS
        };
        let items: Vec<usize> = rows.filter_map(|row| self.item_at_row(row)).collect();
        let mut batch: Vec<(Arc<str>, Option<SystemTime>, u64)> = Vec::new();
        for entry in items.into_iter().filter_map(|ix| view.get(ix)) {
            if self.doc_props.missing(entry) {
                self.doc_props.pending.insert(Arc::clone(&entry.name));
                batch.push((Arc::clone(&entry.name), entry.modified, entry.size));
            }
        }
        if batch.is_empty() {
            return;
        }
        let cancel = self.doc_props.live_cancel();
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let token = self.doc_props.token;
        spawn_thread("doc-props", move || {
            for chunk in batch.chunks(BATCH) {
                let mut found: Vec<Found> = Vec::with_capacity(chunk.len());
                for (name, modified, size) in chunk {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let props = shell.doc_props(&dir.join(&**name)).ok().flatten();
                    found.push((Arc::clone(name), *modified, *size, props));
                }
                if tx.send(AppEvent::DocProps { token, found }).is_err() {
                    return;
                }
            }
        });
    }

    /// Titles and subjects a reader found.
    pub(super) fn doc_props_arrived(
        &mut self,
        token: u64,
        found: Vec<Found>,
        cx: &mut Context<Self>,
    ) {
        if self.doc_props.token != token {
            return;
        }
        for (name, modified, bytes, props) in found {
            self.doc_props.pending.remove(&name);
            let props = props.unwrap_or_default();
            self.doc_props.known.insert(
                name,
                Known {
                    title: props.title.into(),
                    subject: props.subject.into(),
                    modified,
                    bytes,
                },
            );
        }
        // The next frame fills the cells in.
        cx.notify();
    }
}
