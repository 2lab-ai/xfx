//! When the composer's unsent text is kept, and the thread that keeps it.
//!
//! What a draft is and how its file is held are [`crate::draft`]'s. This is
//! [`super::recall`]'s shape for the prompt history, for its reasons: the disk
//! work is one thread's and never the UI's, so no key waits on a disk, and how
//! it went comes back on a channel the UI reads once a turn of its loop.
//!
//! One job is out at a time (`draft_saver.zig`, `vercel-labs/fx` v0.0.21). A
//! text is handed over once it has been still for [`QUIET`]; at once when it is
//! empty and when a prompt was sent or taken, so a crash brings back no text
//! that was sent, but for the moment one write takes.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use crate::draft::{join, Keeper, Place};
use crate::session::SessionId;

const THREAD_NAME: &str = "xfx-draft";

/// How long the text stays unchanged before it is written.
pub(crate) const QUIET: Duration = Duration::from_millis(300);

/// How long a text that could not be written waits to be tried again, when it
/// has not changed meanwhile.
const RETRY: Duration = Duration::from_secs(5);

/// Where the person's own unsent text is: the composer can hold a menu's
/// search or a recalled line instead (`own_draft.zig`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holder {
    Composer,
    /// Lent out by `C-p`.
    Lent,
    /// Behind the line a history walk shows.
    SetAside,
    /// Not in the composer: a prompt that never left and is asked about
    /// ([`super::retry::Row::NotSent`]).
    NotSent,
    /// A menu's search has the composer, which was empty when it opened.
    Nowhere,
}

/// What one turn of the loop sees of that text, without reading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Look {
    pub(crate) holder: Holder,
    /// Counts every change of the composer's text.
    pub(crate) revision: u64,
    /// Which of the prompts that were sent have not reached the log
    /// ([`super::shell::Shell`]'s `unrecorded_text`).
    pub(crate) sent: u64,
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
    /// That change is of what was sent, and waits for no quiet.
    urgent: bool,
    /// The text is not saved: tried again at its next change, every
    /// [`RETRY`], and at the exit.
    owed: bool,
    /// When a job was last handed over.
    tried: Option<Instant>,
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
            urgent: false,
            owed: false,
            tried: None,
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
        // A prompt that was sent, or that the log has now, is not one being
        // typed: until the file says so, a crash would lose it or send it twice.
        self.urgent |= self.seen.is_some_and(|seen| seen.sent != look.sent);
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
        let still = |since: Option<Instant>, wait| {
            since.is_some_and(|at| now.saturating_duration_since(at) >= wait)
        };
        let quiet = if look.empty || self.urgent {
            Duration::ZERO
        } else {
            QUIET
        };
        let due = self.place.as_ref() != Some(&place)
            || still(self.changed, quiet)
            || (self.owed && still(self.tried, RETRY))
            || (last && (self.changed.is_some() || self.owed));
        if due {
            self.tried = Some(now);
        }
        due
    }

    /// Hands the person's text to the thread, for the session [`Self::due`]
    /// was asked about.
    pub(crate) fn hand(&mut self, session: Option<&SessionId>, text: String) {
        let Some(place) = self.place_of(session) else {
            return;
        };
        self.changed = None;
        self.urgent = false;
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
        let mut desk = Desk::default();
        for job in received {
            #[cfg(feature = "fault-injection")]
            while super::fault::injected(super::fault::Fault::DraftDisk) {
                std::thread::park();
            }
            // Nobody left to tell is a session that has ended.
            let _ = done.send(work(&mut desk, job));
        }
    })?;
    Ok((jobs, outcomes))
}

/// The folders the thread has in hand.
#[derive(Debug, Default)]
struct Desk {
    /// The one the text belongs to.
    keeper: Option<Keeper>,
    /// The ones it left while it could not be saved there: each still has its
    /// copy, and what it keeps once the text is safe elsewhere.
    left: Vec<(Keeper, String)>,
}

impl Desk {
    /// Opens `place`, or goes back to it where the text still is: the composer
    /// has that text, so only what it stands behind is a draft to bring back.
    fn open(&mut self, place: Place) -> (Keeper, std::io::Result<Option<String>>) {
        let back = self
            .left
            .iter()
            .position(|(keeper, _)| *keeper.place() == place && keeper.holds_its_own());
        if let Some(at) = back {
            let (keeper, left) = self.left.swap_remove(at);
            return (keeper, Ok(Some(left).filter(|left| !left.is_empty())));
        }
        self.left.retain(|(keeper, _)| *keeper.place() != place);
        Keeper::open(place)
    }
}

fn work(desk: &mut Desk, job: Job) -> Done {
    let (text, read) = match job {
        Job::Keep(text) => {
            let shut = desk.keeper.as_mut().filter(|keeper| keeper.is_shut());
            (text, shut.map(Keeper::reopen))
        }
        Job::Move { place, text, left } => {
            let (opened, read) = desk.open(place);
            if let Some(leaving) = desk.keeper.replace(opened) {
                desk.left.push((leaving, left));
            }
            (text, Some(read))
        }
    };
    let Some(keeper) = desk.keeper.as_mut() else {
        return Done::default();
    };
    // A file this window has just met is not removed for want of a text.
    let met = read.is_some();
    let read = read.unwrap_or(Ok(None));
    let written = match &read {
        Err(err) if keeper.is_shut() => Err(err.to_string()),
        _ if met && text.is_empty() => Ok(()),
        _ => {
            let kept = read.as_ref().ok().and_then(Option::as_deref);
            keeper
                .keep(&join(kept.unwrap_or_default(), &text))
                .map_err(|err| err.to_string())
        }
    };
    // Only now does it go from where it was: until it is saved here, that is
    // the one copy -- and one that was sent or cleared has none.
    if written.is_ok() || text.is_empty() {
        for (keeper, left) in desk.left.drain(..) {
            keeper.leave(&left);
        }
    }
    let trouble = match (&written, &read) {
        (Err(err), _) => Some(format!("unsent text is not saved: {err}")),
        (_, Err(err)) => Some(format!("unsent text was not brought back: {err}")),
        _ => None,
    };
    Done {
        kept: read.ok().flatten(),
        unsaved: written.is_err(),
        trouble,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    struct Home(tempfile::TempDir);

    impl Home {
        fn new() -> Self {
            Self(tempfile::tempdir().expect("a home"))
        }

        fn profile(&self) -> PathBuf {
            self.0.path().join(".xfx")
        }

        fn unstarted(&self) -> Place {
            Place::unstarted(&self.profile(), self.0.path())
        }

        fn session(&self, id: &str) -> Place {
            Place::session(&self.profile(), &SessionId::parse(id).expect("an id"))
        }

        fn folder(&self, id: &str) -> PathBuf {
            self.profile().join("sessions").join(id)
        }

        fn make(&self, id: &str) {
            crate::profile_home::ensure(&self.profile(), &self.folder(id)).expect("a session");
        }

        /// Every draft on disk, by the kind of its folder.
        fn drafts(&self) -> Vec<(String, String)> {
            let mut found = Vec::new();
            for kind in ["drafts", "sessions"] {
                for folder in std::fs::read_dir(self.profile().join(kind))
                    .into_iter()
                    .flatten()
                {
                    let file = folder.expect("a folder").path().join("draft.json");
                    if let Ok(bytes) = std::fs::read(file) {
                        let kept: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                        let text = kept["content"].as_str().unwrap().to_string();
                        found.push((kind.to_string(), text));
                    }
                }
            }
            found
        }
    }

    const ID: &str = "1730000000001-0123456789abcdef";
    const OTHER: &str = "1730000000002-0123456789abcdef";

    fn moved(place: Place, text: &str) -> Job {
        Job::Move {
            place,
            text: text.to_string(),
            left: String::new(),
        }
    }

    fn keep(text: &str) -> Job {
        Job::Keep(text.to_string())
    }

    fn only(kind: &str, text: &str) -> Vec<(String, String)> {
        vec![(kind.to_string(), text.to_string())]
    }

    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }

    /// The ways a session's folder cannot be opened, and each one put right.
    type Way = (&'static str, fn(&Home), fn(&Home));
    const SHUT: [Way; 2] = [
        ("removed", |_| {}, |home| home.make(ID)),
        (
            "refused",
            |home| {
                home.make(ID);
                chmod(&home.folder(ID), 0o755);
            },
            |home| chmod(&home.folder(ID), 0o700),
        ),
    ];

    #[test]
    fn text_moved_to_a_folder_that_cannot_be_opened_stays_where_it_was_until_it_is_saved() {
        for (how, shut, open) in SHUT {
            let home = Home::new();
            let mut desk = Desk::default();
            work(&mut desk, moved(home.unstarted(), "typed"));
            assert_eq!(home.drafts(), only("drafts", "typed"), "{how}");
            shut(&home);
            for job in [moved(home.session(ID), "typed"), keep("typed more")] {
                let done = work(&mut desk, job);
                assert!(done.unsaved, "{how}: a lost text was called saved");
                let said = done.trouble.expect("words for it");
                assert!(said.contains("unsent text is not saved"), "{how}: {said}");
                assert_eq!(home.drafts(), only("drafts", "typed"), "{how}");
            }
            open(&home);
            let done = work(&mut desk, keep("typed more"));
            assert!(!done.unsaved && done.trouble.is_none(), "{how}: {done:?}");
            assert_eq!(home.drafts(), only("sessions", "typed more"), "{how}");
        }
    }

    #[test]
    fn text_sent_while_its_folder_cannot_be_opened_is_nowhere() {
        for (how, shut, _) in SHUT {
            let home = Home::new();
            let mut desk = Desk::default();
            work(&mut desk, moved(home.unstarted(), "typed"));
            shut(&home);
            work(&mut desk, moved(home.session(ID), "typed"));
            work(&mut desk, keep(""));
            assert_eq!(home.drafts(), [], "{how}: what was sent was kept");
        }
    }

    #[test]
    fn a_folder_opened_late_gives_the_draft_it_kept_and_loses_neither_text() {
        let home = Home::new();
        home.make(ID);
        let mut other = Desk::default();
        work(&mut other, moved(home.session(ID), "kept there"));
        drop(other);
        chmod(&home.folder(ID), 0o755);
        for text in ["typed", ""] {
            chmod(&home.folder(ID), 0o755);
            let mut desk = Desk::default();
            let done = work(&mut desk, moved(home.session(ID), text));
            assert!(done.unsaved && done.kept.is_none(), "{text:?}: {done:?}");
            chmod(&home.folder(ID), 0o700);
            let done = work(&mut desk, keep(text));
            assert_eq!(done.kept.as_deref(), Some("kept there"), "{text:?}");
            assert_eq!(
                home.drafts(),
                only("sessions", &join("kept there", text)),
                "{text:?}"
            );
            work(&mut desk, keep("kept there"));
        }
    }

    #[test]
    fn a_draft_found_by_a_folder_opened_late_stands_once_before_each_later_edit() {
        let home = Home::new();
        home.make(ID);
        work(&mut Desk::default(), moved(home.session(ID), "kept there"));
        chmod(&home.folder(ID), 0o755);
        let id = SessionId::parse(ID).expect("an id");
        let mut drafts = Drafts::new(Some((home.profile(), home.0.path().to_path_buf())));
        let mut hand = |text: &str| {
            drafts.hand(Some(&id), text.to_string());
            assert!(drafts.wait(Instant::now() + Duration::from_secs(30)));
        };
        hand("typed");
        chmod(&home.folder(ID), 0o700);
        for text in ["typed", "typed more", "typed more still"] {
            hand(text);
            assert_eq!(home.drafts(), only("sessions", &join("kept there", text)));
        }
        assert_eq!(drafts.take_offered().as_deref(), Some("kept there"));
    }

    #[test]
    fn text_that_goes_back_where_it_still_is_belongs_there_again() {
        let home = Home::new();
        let mut desk = Desk::default();
        work(&mut desk, moved(home.unstarted(), "typed"));
        work(&mut desk, moved(home.session(ID), "typed"));
        let done = work(&mut desk, moved(home.unstarted(), "typed more"));
        assert_eq!(done.kept, None, "the composer has it already");
        assert!(!done.unsaved, "{done:?}");
        assert_eq!(home.drafts(), only("drafts", "typed more"));
    }

    #[test]
    fn a_draft_another_window_wrote_since_is_not_removed_with_the_text_that_left() {
        let home = Home::new();
        home.make(ID);
        let mut desk = Desk::default();
        work(&mut desk, moved(home.session(ID), "typed"));
        // The session is let go of with the text still in its folder, and
        // another window opens it and writes its own.
        work(&mut desk, moved(home.session(OTHER), "typed"));
        let mut other = Desk::default();
        work(&mut other, moved(home.session(ID), ""));
        work(&mut other, keep("another window's"));
        home.make(OTHER);
        work(&mut desk, keep("typed"));
        let mut found = home.drafts();
        found.sort();
        let both = [
            only("sessions", "another window's"),
            only("sessions", "typed"),
        ]
        .concat();
        assert_eq!(found, both);
    }

    #[test]
    fn a_draft_the_new_folder_kept_is_offered_though_the_text_brought_there_is_not_saved() {
        let home = Home::new();
        let mut first = Desk::default();
        work(&mut first, moved(home.unstarted(), "kept"));
        drop(first);
        let long = "x".repeat(crate::draft::MAX_BYTES + 1);
        let done = work(&mut Desk::default(), moved(home.unstarted(), &long));
        assert_eq!(done.kept.as_deref(), Some("kept"));
        assert!(done.unsaved);
        assert!(done.trouble.is_some_and(|said| said.contains("not saved")));
        assert_eq!(home.drafts(), only("drafts", "kept"));
    }
}
