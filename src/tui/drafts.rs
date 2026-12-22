//! When the composer's unsent text is kept, and the thread that keeps it.
//!
//! What a draft is and how its file is held are [`crate::draft`]'s. This is
//! [`super::recall`]'s shape for the prompt history, for its reasons: the disk
//! work is one thread's and never the UI's, so no key waits on a disk, and how
//! it went comes back on a channel the UI reads once a turn of its loop.
//!
//! One job is out at a time (`draft_saver.zig`, `vercel-labs/fx` v0.0.21). A
//! text is handed over once it has been still for [`QUIET`]; an empty one at
//! once, so a crash after a send never brings the sent text back.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use crate::draft::{join, Keeper, Place};
use crate::session::SessionId;

const THREAD_NAME: &str = "xfx-draft";

/// How long the text stays unchanged before it is written.
pub(crate) const QUIET: Duration = Duration::from_millis(300);

/// Where the person's own unsent text is: the composer can hold a menu's
/// search or a recalled line instead (`own_draft.zig`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holder {
    Composer,
    /// Lent out by `C-p`.
    Lent,
    /// Behind the line a history walk shows.
    SetAside,
    /// A menu's search has the composer, which was empty when it opened.
    Nowhere,
}

/// What one turn of the loop sees of that text, without reading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Look {
    pub(crate) holder: Holder,
    /// Counts every change of the composer's text.
    pub(crate) revision: u64,
    pub(crate) empty: bool,
}

#[derive(Debug)]
enum Job {
    /// The text belongs to `place` now. The folder it leaves keeps `left`: a
    /// draft of its own the composer never took, or nothing.
    Move {
        place: Place,
        text: String,
        left: String,
    },
    Keep(String),
}

/// How one job went.
#[derive(Debug, Default)]
struct Done {
    /// The draft the folder moved to kept.
    kept: Option<String>,
    /// Whether the text could not be written.
    unsaved: bool,
    /// What went wrong, for the person: with the text, or with that draft.
    trouble: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Drafts {
    /// The profile and the workspace, or `None`: nothing is kept -- a session
    /// with no profile, and a shell a test built unless it says otherwise.
    home: Option<(PathBuf, PathBuf)>,
    /// Whose folder the text goes to, once the thread has been told.
    place: Option<Place>,
    /// Started with the first job.
    jobs: Option<Sender<Job>>,
    done: Option<Receiver<Done>>,
    busy: bool,
    /// The draft read back, until the composer takes it. Its file keeps it
    /// meanwhile, in front of what is typed.
    offered: Option<String>,
    seen: Option<Look>,
    /// When the text changed, while that change has not been handed over.
    changed: Option<Instant>,
    /// The last write failed: tried again at the next change, or at the exit.
    owed: bool,
    /// One warning per run of failures.
    warned: bool,
    failure: Option<String>,
}

impl Drafts {
    pub(crate) fn new(home: Option<(PathBuf, PathBuf)>) -> Self {
        Self {
            home,
            place: None,
            jobs: None,
            done: None,
            busy: false,
            offered: None,
            seen: None,
            changed: None,
            owed: false,
            warned: false,
            failure: None,
        }
    }

    fn place_of(&self, session: Option<&SessionId>) -> Option<Place> {
        let (profile, workspace) = self.home.as_ref()?;
        Some(match session {
            Some(id) => Place::session(profile, id),
            None => Place::unstarted(profile, workspace),
        })
    }

    /// Whether the text has to be handed over now ([`Self::hand`]): `session`
    /// is the one it belongs to, `None` before one is saved, and `last` is the
    /// exit, which waits for no quiet.
    pub(crate) fn due(
        &mut self,
        session: Option<&SessionId>,
        look: Look,
        now: Instant,
        last: bool,
    ) -> bool {
        let Some(place) = self.place_of(session) else {
            return false;
        };
        if self.seen != Some(look) {
            // The composer a session starts with is no change.
            if self.seen.is_some() || !look.empty {
                self.changed = Some(now);
            }
            self.seen = Some(look);
        }
        if self.busy {
            return false;
        }
        if self.place.as_ref() != Some(&place) {
            return true;
        }
        if last {
            return self.changed.is_some() || self.owed;
        }
        self.changed
            .is_some_and(|at| look.empty || now.saturating_duration_since(at) >= QUIET)
    }

    /// Hands the person's text to the thread, for the session [`Self::due`]
    /// was asked about.
    pub(crate) fn hand(&mut self, session: Option<&SessionId>, text: String) {
        let Some(place) = self.place_of(session) else {
            return;
        };
        self.changed = None;
        self.owed = false;
        let job = if self.place.as_ref() == Some(&place) {
            Job::Keep(join(self.offered.as_deref().unwrap_or_default(), &text))
        } else {
            self.place = Some(place.clone());
            let left = self.offered.take().unwrap_or_default();
            Job::Move { place, text, left }
        };
        if self.jobs.is_none() {
            match start() {
                Ok((jobs, done)) => {
                    self.jobs = Some(jobs);
                    self.done = Some(done);
                }
                Err(err) => {
                    self.home = None;
                    return self.failed(format!("unsent text is not saved: {err}"));
                }
            }
        }
        self.busy = self
            .jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(job).is_ok());
    }

    /// Takes what the thread has said, and never waits for it.
    pub(crate) fn collect(&mut self) {
        while let Some(Ok(done)) = self.done.as_ref().map(Receiver::try_recv) {
            self.take(done);
        }
    }

    /// Waits until no job is out. `false` when one still is at `deadline`.
    pub(crate) fn wait(&mut self, deadline: Instant) -> bool {
        while self.busy {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.done.as_ref().map(|done| done.recv_timeout(left)) {
                Some(Ok(done)) => self.take(done),
                _ => return false,
            }
        }
        true
    }

    fn take(&mut self, done: Done) {
        self.busy = false;
        self.owed |= done.unsaved;
        if done.kept.is_some() {
            self.offered = done.kept;
        }
        match done.trouble {
            Some(reason) => self.failed(reason),
            None => self.warned = false,
        }
    }

    fn failed(&mut self, reason: String) {
        if !std::mem::replace(&mut self.warned, true) {
            self.failure = Some(reason);
        }
    }

    /// The words of a failure that has to be said, once.
    pub(crate) fn failure(&mut self) -> Option<String> {
        self.failure.take()
    }

    /// The draft read back, for an empty composer to take -- once what was in
    /// the composer before it is out of the file.
    pub(crate) fn take_offered(&mut self) -> Option<String> {
        if self.busy || self.changed.is_some() {
            return None;
        }
        self.offered.take()
    }
}

fn start() -> std::io::Result<(Sender<Job>, Receiver<Done>)> {
    let (jobs, received) = mpsc::channel();
    let (done, outcomes) = mpsc::channel();
    super::signals::spawn_unsignalled(THREAD_NAME, move || {
        let mut keeper = None;
        for job in received {
            #[cfg(feature = "fault-injection")]
            while super::fault::injected(super::fault::Fault::DraftDisk) {
                std::thread::park();
            }
            // Nobody left to tell is a session that has ended.
            let _ = done.send(work(&mut keeper, job));
        }
    })?;
    Ok((jobs, outcomes))
}

fn work(keeper: &mut Option<Keeper>, job: Job) -> Done {
    let (written, read) = match job {
        Job::Keep(text) => (
            keeper.as_mut().map_or(Ok(()), |it| it.keep(&text)),
            Ok(None),
        ),
        Job::Move { place, text, left } => {
            let (mut opened, read) = Keeper::open(place);
            // In its new folder before it goes from the old one: a crash
            // between the two loses nothing.
            let written = if text.is_empty() {
                Ok(())
            } else {
                let kept = read.as_ref().ok().and_then(Option::as_deref);
                opened.keep(&join(kept.unwrap_or_default(), &text))
            };
            if let Some(mut leaving) = keeper.replace(opened) {
                let _ = leaving.keep(&left);
            }
            (written, read)
        }
    };
    let unsaved = written.is_err();
    let trouble = match (&written, &read) {
        (Err(err), _) => Some(format!("unsent text is not saved: {err}")),
        (_, Err(err)) => Some(format!("unsent text was not brought back: {err}")),
        _ => None,
    };
    Done {
        kept: read.ok().flatten(),
        unsaved,
        trouble,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_draft_the_new_folder_kept_is_offered_though_the_text_brought_there_is_not_saved() {
        let home = tempfile::tempdir().expect("a home");
        let profile = home.path().join(".xfx");
        let place = || Place::unstarted(&profile, home.path());
        let (mut keeper, _) = Keeper::open(place());
        keeper.keep("kept").expect("saved");
        drop(keeper);
        let done = work(
            &mut None,
            Job::Move {
                place: place(),
                text: "x".repeat(crate::draft::MAX_BYTES + 1),
                left: String::new(),
            },
        );
        assert_eq!(done.kept.as_deref(), Some("kept"));
        assert!(done.unsaved);
        assert!(done.trouble.is_some_and(|said| said.contains("not saved")));
        assert_eq!(Keeper::open(place()).1.unwrap().as_deref(), Some("kept"));
    }
}
