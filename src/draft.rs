//! The text a person typed and did not send, kept in one small file so that a
//! crash, a quit or another session loses none of it (`draft_file.zig` and
//! `draft_saver.zig`, `vercel-labs/fx` v0.0.21).
//!
//! A saved session keeps `draft.json` in its own folder, which only the window
//! that writes the session uses. A session that has not started keeps it in
//! `~/.xfx/drafts/<workspace hash>/`, which every window of one workspace
//! names: the first one holds it by a lock, and another neither reads nor
//! writes it.
//!
//! The file is the owner's alone, `0600` in a `0700` folder, replaced by a
//! rename. One that is a link, another account's, open to others, too big or
//! not a draft is never shown. It reaches no log, no report and no session.
//!
//! This file does the disk work and knows neither a clock nor a thread: when
//! it is called, and off which one, is `crate::tui`'s.

use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::profile_home;
use crate::provider::profile;
use crate::session::store::SessionStore;
use crate::session::SessionId;

const FILE: &str = "draft.json";
#[cfg(unix)]
const LOCK: &str = "draft.lock";
const SCHEMA_VERSION: u32 = 1;

/// The most text one draft holds, which is the most a composer does.
pub const MAX_BYTES: usize = 8 * 1024 * 1024;

/// A draft untouched for longer is dropped.
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How long a shared folder's lock is asked for: a window that has just been
/// killed lets go of it at once, or as soon as a child it was starting has.
#[cfg(unix)]
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// What stands between two texts that become one.
pub const SEPARATOR: &str = "\n\n";

/// `kept`, and under it what was typed before it could come back.
pub fn join(kept: &str, typed: &str) -> String {
    let between = if kept.is_empty() || typed.is_empty() {
        ""
    } else {
        SEPARATOR
    };
    [kept, between, typed].concat()
}

/// The file. A field an older build wrote beside these is ignored.
#[derive(Debug, Serialize, Deserialize)]
struct Draft {
    schema_version: u32,
    content: String,
}

/// Where a draft is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    profile: PathBuf,
    folder: PathBuf,
    /// Whether another window can name the same folder, so that a lock says
    /// whose it is and the first text makes it.
    shared: bool,
}

impl Place {
    /// The one a session that has not started has in `workspace`.
    pub fn unstarted(profile: &Path, workspace: &Path) -> Self {
        use sha2::{Digest, Sha256};
        let name: String = Sha256::digest(workspace.as_os_str().as_encoded_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self {
            profile: profile.to_path_buf(),
            folder: profile.join("drafts").join(name),
            shared: true,
        }
    }

    /// A saved session's own.
    pub fn session(profile: &Path, id: &SessionId) -> Self {
        Self {
            profile: profile.to_path_buf(),
            folder: SessionStore::read_only(profile).session_dir(id),
            shared: false,
        }
    }

    fn file(&self) -> PathBuf {
        self.folder.join(FILE)
    }
}

/// Whose the folder is.
#[derive(Debug)]
enum Hold {
    /// This window's to write -- by its lock, when the folder is shared.
    Ours { _lock: Option<Lock> },
    /// A shared folder nobody has made: this window's first text makes it, so
    /// a launch that keeps nothing leaves nothing.
    Unmade,
    /// Another window's: neither shown nor written.
    Theirs,
    /// It could not be opened -- not there, refused, or its draft not read,
    /// which may be a good one. Nothing is kept here, and that is an error,
    /// until [`Keeper::reopen`] gets in.
    Shut,
}

/// One folder's draft, for as long as the composer's text belongs to it.
#[derive(Debug)]
pub struct Keeper {
    place: Place,
    hold: Hold,
    /// The text the file is known to hold, so one that has not changed is not
    /// written again and its age runs on.
    kept: Option<u64>,
}

impl Keeper {
    /// Takes `place`, and reads back the draft it keeps.
    ///
    /// An error says why none is shown. The folder is still this window's when
    /// only the file was refused: the next text replaces it.
    pub fn open(place: Place) -> (Self, io::Result<Option<String>>) {
        let mut keeper = Self {
            place,
            hold: Hold::Shut,
            kept: None,
        };
        let read = keeper.reopen();
        (keeper, read)
    }

    pub fn place(&self) -> &Place {
        &self.place
    }

    /// Whether the folder could not be opened, so nothing is kept in it.
    pub fn is_shut(&self) -> bool {
        matches!(self.hold, Hold::Shut)
    }

    /// Tries a folder that is shut again, as [`Self::open`] did.
    pub fn reopen(&mut self) -> io::Result<Option<String>> {
        if !profile_home::check(&self.place.profile, &self.place.folder)? {
            if !self.place.shared {
                return Err(gone(&self.place.folder));
            }
            self.hold = Hold::Unmade;
            return Ok(None);
        }
        let hold = self.claim()?;
        if matches!(hold, Hold::Theirs) {
            self.hold = hold;
            return Ok(None);
        }
        let read = read(&self.place.file());
        match &read {
            Err(err) if err.kind() != io::ErrorKind::InvalidData => return read,
            Ok(Some(text)) => self.kept = Some(hash(text)),
            _ => {}
        }
        self.hold = hold;
        read
    }

    fn claim(&self) -> io::Result<Hold> {
        if !self.place.shared {
            return Ok(Hold::Ours { _lock: None });
        }
        Ok(match Lock::take(&self.place.folder)? {
            Some(lock) => Hold::Ours { _lock: Some(lock) },
            None => Hold::Theirs,
        })
    }

    /// Whether the file holds what this window last wrote there.
    pub fn holds_its_own(&self) -> bool {
        self.kept.is_some() && self.on_disk() == self.kept
    }

    fn on_disk(&self) -> Option<u64> {
        read(&self.place.file()).ok().flatten().as_deref().map(hash)
    }

    /// The text is another folder's now: this one keeps `left` of it, a draft
    /// of its own the composer never took, or nothing. Not over what another
    /// window has written here since.
    pub fn leave(mut self, left: &str) {
        let theirs = self.kept.is_some() && self.on_disk().is_some_and(|it| Some(it) != self.kept);
        if !theirs {
            let _ = self.keep(left);
        }
    }

    /// Keeps `text`, or removes the draft when there is none. Nothing, in a
    /// folder that is another window's.
    pub fn keep(&mut self, text: &str) -> io::Result<()> {
        if text.is_empty() {
            return self.remove();
        }
        if matches!(self.hold, Hold::Unmade) {
            profile_home::ensure(&self.place.profile, &self.place.folder)?;
            let hold = self.claim()?;
            // Another window made it first, and left a draft there that this
            // one never showed: not this one's to write over.
            self.hold = if fs::symlink_metadata(self.place.file()).is_ok() {
                Hold::Theirs
            } else {
                hold
            };
        }
        if self.is_shut() {
            return Err(io::Error::other("its folder could not be opened"));
        }
        if matches!(self.hold, Hold::Theirs) || self.kept == Some(hash(text)) {
            return Ok(());
        }
        self.kept = None;
        if text.len() > MAX_BYTES {
            return Err(io::Error::other("it is too long"));
        }
        if !profile_home::check(&self.place.profile, &self.place.folder)? {
            return Err(gone(&self.place.folder));
        }
        let body = serde_json::to_vec(&Draft {
            schema_version: SCHEMA_VERSION,
            content: text.to_string(),
        })?;
        profile::replace_private_file(&self.place.folder, &self.place.file(), &body)?;
        self.kept = Some(hash(text));
        Ok(())
    }

    fn remove(&mut self) -> io::Result<()> {
        if !matches!(self.hold, Hold::Ours { .. })
            || !profile_home::check(&self.place.profile, &self.place.folder)?
        {
            return Ok(());
        }
        self.kept = None;
        match fs::remove_file(self.place.file()) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        }
    }
}

fn hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn gone(folder: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{} is not there", folder.display()),
    )
}

/// The draft at `path`, or `None` when there is none, or only an old one,
/// which goes. A file that is not a private draft is `InvalidData`, and left
/// as it is.
fn read(path: &Path) -> io::Result<Option<String>> {
    let refused = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("its file {why}: {}", path.display()),
        ))
    };
    let file = match profile_home::open_private(path, File::options().read(true)) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        opened => opened?,
    };
    let metadata = file.metadata()?;
    let written = metadata.modified()?;
    if SystemTime::now()
        .duration_since(written)
        .is_ok_and(|age| age > MAX_AGE)
    {
        fs::remove_file(path)?;
        return Ok(None);
    }
    // An escape in JSON takes six bytes for one.
    let limit = MAX_BYTES as u64 * 6 + 128;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return refused("is too big");
    }
    match serde_json::from_slice::<Draft>(&bytes) {
        Ok(draft) if draft.schema_version != SCHEMA_VERSION => refused("is another version's"),
        Ok(draft) if draft.content.len() > MAX_BYTES => refused("is too big"),
        Ok(draft) => Ok(Some(draft.content).filter(|text| !text.is_empty())),
        Err(_) => refused("is not a draft"),
    }
}

/// A shared folder's lock. Let go of by name rather than by its last close,
/// which a child being started would hold up.
#[derive(Debug)]
struct Lock {
    #[cfg(unix)]
    file: File,
}

impl Lock {
    #[cfg(unix)]
    fn take(folder: &Path) -> io::Result<Option<Self>> {
        match profile::lock_private(&folder.join(LOCK), LOCK_WAIT) {
            Ok(file) => Ok(Some(Self { file })),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// No `flock` to take.
    #[cfg(not(unix))]
    fn take(_folder: &Path) -> io::Result<Option<Self>> {
        Ok(Some(Self {}))
    }
}

#[cfg(unix)]
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self.file, rustix::fs::FlockOperation::Unlock);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    use std::os::unix::fs::{symlink, PermissionsExt};

    struct Home {
        root: tempfile::TempDir,
    }

    impl Home {
        fn new() -> Self {
            Self {
                root: tempfile::tempdir().unwrap(),
            }
        }

        fn profile(&self) -> PathBuf {
            self.root.path().join(".xfx")
        }

        fn unstarted(&self) -> Place {
            Place::unstarted(&self.profile(), Path::new("/work/here"))
        }

        /// A saved session's folder, as its store made it.
        fn session(&self) -> Place {
            let place = Place::session(&self.profile(), &SessionId::generate());
            profile_home::ensure(&place.profile, &place.folder).unwrap();
            place
        }
    }

    const PLANTED: &[u8] = br#"{"schema_version":1,"content":"planted"}"#;

    fn plant(place: &Place, bytes: &[u8]) {
        profile_home::ensure(&place.profile, &place.folder).unwrap();
        profile::replace_private_file(&place.folder, &place.file(), bytes).unwrap();
    }

    /// What a window that opens `place` is shown.
    fn shown(place: &Place) -> Option<String> {
        Keeper::open(place.clone()).1.expect("a draft or none")
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn a_draft_reads_back_as_typed_from_a_private_file_and_no_text_leaves_none() {
        let home = Home::new();
        for place in [home.unstarted(), home.session()] {
            let typed = "\tone \"two\"\n\nthree \u{e9} \u{1f468}\u{200d}\u{1f469}";
            let (mut keeper, read) = Keeper::open(place.clone());
            assert_eq!(read.unwrap(), None);
            keeper.keep("first").unwrap();
            keeper.keep(typed).unwrap();
            assert_eq!(mode(&place.file()), 0o600);
            assert_eq!(mode(&place.folder), 0o700);
            drop(keeper);
            let (mut keeper, read) = Keeper::open(place.clone());
            assert_eq!(read.unwrap().as_deref(), Some(typed));
            keeper.keep("").unwrap();
            // Nothing is left of it, a stage included.
            let left: Vec<_> = fs::read_dir(&place.folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .filter(|name| name != LOCK)
                .collect();
            assert!(left.is_empty(), "{left:?}");
        }
    }

    #[test]
    fn a_launch_that_keeps_nothing_makes_nothing_and_the_first_text_makes_private_folders() {
        let home = Home::new();
        let (mut keeper, read) = Keeper::open(home.unstarted());
        assert_eq!(read.unwrap(), None);
        keeper.keep("").unwrap();
        assert!(!home.profile().exists());
        keeper.keep("words").unwrap();
        for folder in [home.profile(), home.profile().join("drafts")] {
            assert_eq!(mode(&folder), 0o700, "{folder:?}");
        }
        let elsewhere = Place::unstarted(&home.profile(), Path::new("/work/there"));
        assert_ne!(elsewhere, home.unstarted());
        assert_eq!(shown(&elsewhere), None);
    }

    #[test]
    fn the_first_window_to_type_has_a_shared_folder_and_no_other_reads_or_writes_it() {
        let home = Home::new();
        let place = home.unstarted();
        // Both open before either has typed.
        let (mut first, _) = Keeper::open(place.clone());
        let (mut second, _) = Keeper::open(place.clone());
        first.keep("the first's").unwrap();
        second.keep("the second's").unwrap();
        second.keep("").unwrap();
        let (mut third, read) = Keeper::open(place.clone());
        assert_eq!(read.unwrap(), None, "another window was shown the text");
        third.keep("the third's").unwrap();
        drop(first);
        // The lock is free now, and the draft there is still neither's.
        second.keep("the second's again").unwrap();
        third.keep("the third's again").unwrap();
        assert_eq!(shown(&place).as_deref(), Some("the first's"));
    }

    #[test]
    fn a_window_that_makes_the_folder_late_does_not_write_over_a_draft_left_there() {
        let home = Home::new();
        let place = home.unstarted();
        let (mut late, _) = Keeper::open(place.clone());
        let (mut first, _) = Keeper::open(place.clone());
        first.keep("left behind").unwrap();
        drop(first);
        late.keep("typed since").unwrap();
        drop(late);
        assert_eq!(shown(&place).as_deref(), Some("left behind"));
    }

    #[test]
    fn a_file_that_is_not_a_private_draft_is_refused_and_the_next_text_replaces_it() {
        type Spoil = fn(&Place);
        let cases: [(&str, Spoil); 9] = [
            ("is a symbolic link", |place| {
                let target = place.profile.join("target");
                fs::rename(place.file(), &target).unwrap();
                symlink(target, place.file()).unwrap();
            }),
            ("has a second name", |place| {
                fs::hard_link(place.file(), place.profile.join("target")).unwrap();
            }),
            ("is not private", |place| chmod(&place.file(), 0o640)),
            ("is not a regular file", |place| {
                fs::remove_file(place.file()).unwrap();
                let mut mkfifo = crate::process::command("mkfifo");
                mkfifo.arg("-m").arg("600").arg(place.file());
                assert!(crate::process::status(&mut mkfifo).unwrap().success());
            }),
            ("is too big", |place| {
                let file = File::options().write(true).open(place.file()).unwrap();
                file.set_len(MAX_BYTES as u64 * 6 + 129).unwrap();
            }),
            ("is too big", |place| {
                let long = "x".repeat(MAX_BYTES + 1);
                let body = format!(r#"{{"schema_version":1,"content":"{long}"}}"#);
                plant(place, body.as_bytes());
            }),
            ("is not a draft", |place| {
                plant(place, br#"{"schema_version":1,"cont"#)
            }),
            ("is not a draft", |place| {
                plant(place, b"{\"schema_version\":1,\"content\":\"\xff\"}");
            }),
            ("is another version's", |place| {
                plant(place, br#"{"schema_version":2,"content":"planted"}"#);
            }),
        ];
        for (why, spoil) in cases {
            let home = Home::new();
            for place in [home.unstarted(), home.session()] {
                plant(&place, PLANTED);
                assert_eq!(shown(&place).as_deref(), Some("planted"));
                spoil(&place);
                let kind = || fs::symlink_metadata(place.file()).unwrap().file_type();
                let before = kind();
                let (mut keeper, read) = Keeper::open(place.clone());
                let refused = read.expect_err(why);
                assert!(refused.to_string().contains(why), "{why}: {refused}");
                assert_eq!(before, kind(), "{why}: the refusal changed the file");
                keeper.keep("typed since").unwrap();
                drop(keeper);
                assert_eq!(shown(&place).as_deref(), Some("typed since"), "{why}");
                assert!(kind().is_file(), "{why}");
                // What a link led to is as it was.
                let target = place.profile.join("target");
                if target.exists() {
                    assert_eq!(fs::read(&target).unwrap(), PLANTED, "{why}");
                    fs::remove_file(target).unwrap();
                }
            }
        }
    }

    #[test]
    fn a_folder_whose_lock_is_not_private_is_shut_and_its_draft_neither_shown_nor_changed() {
        type Spoil = fn(&Path);
        let cases: [(&str, Spoil); 4] = [
            ("is a symbolic link", |lock| {
                let target = lock.with_file_name("target");
                fs::rename(lock, &target).unwrap();
                symlink(target, lock).unwrap();
            }),
            ("has a second name", |lock| {
                fs::hard_link(lock, lock.with_file_name("target")).unwrap();
            }),
            ("is not private", |lock| chmod(lock, 0o666)),
            ("is not a regular file", |lock| {
                fs::remove_file(lock).unwrap();
                let mut mkfifo = crate::process::command("mkfifo");
                mkfifo.arg("-m").arg("600").arg(lock);
                assert!(crate::process::status(&mut mkfifo).unwrap().success());
            }),
        ];
        for (why, spoil) in cases {
            let home = Home::new();
            let place = home.unstarted();
            let lock = place.folder.join(LOCK);
            Keeper::open(place.clone()).0.keep("planted").unwrap();
            spoil(&lock);
            let (mut keeper, read) = Keeper::open(place.clone());
            let refused = read.expect_err(why).to_string();
            assert!(refused.contains(why) && refused.contains(LOCK), "{refused}");
            assert!(keeper.is_shut(), "{why}");
            assert!(keeper.keep("typed since").is_err(), "{why}");
            keeper.leave("");
            let _ = fs::remove_file(lock.with_file_name("target"));
            fs::remove_file(&lock).unwrap();
            assert_eq!(shown(&place).as_deref(), Some("planted"), "{why}");
        }
    }

    #[test]
    fn a_folder_that_is_a_link_or_open_to_others_is_neither_read_nor_written() {
        for linked in [true, false] {
            let home = Home::new();
            for place in [home.unstarted(), home.session()] {
                plant(&place, PLANTED);
                let above = place.folder.parent().unwrap().to_path_buf();
                let aside = home.root.path().join("aside");
                for level in [place.folder.clone(), above] {
                    if linked {
                        fs::rename(&level, &aside).unwrap();
                        symlink(&aside, &level).unwrap();
                    } else {
                        chmod(&level, 0o750);
                    }
                    let (mut keeper, read) = Keeper::open(place.clone());
                    assert!(read.is_err(), "{level:?}: {read:?}");
                    let _ = keeper.keep("typed since");
                    let _ = keeper.keep("");
                    if linked {
                        fs::remove_file(&level).unwrap();
                        fs::rename(&aside, &level).unwrap();
                    } else {
                        chmod(&level, 0o700);
                    }
                    assert_eq!(shown(&place).as_deref(), Some("planted"), "{level:?}");
                }
                // And one swapped while this window has it.
                let (mut keeper, _) = Keeper::open(place.clone());
                fs::rename(&place.folder, &aside).unwrap();
                symlink(&aside, &place.folder).unwrap();
                assert!(keeper.keep("typed since").is_err());
                assert!(keeper.keep("").is_err(), "removed through the link");
                assert!(aside.join(FILE).exists());
                fs::remove_file(&place.folder).unwrap();
                fs::remove_dir_all(&aside).unwrap();
            }
        }
    }

    #[test]
    fn a_draft_untouched_for_thirty_days_is_dropped_and_showing_one_does_not_renew_it() {
        let home = Home::new();
        let place = home.session();
        plant(&place, PLANTED);
        let aged = |age: Duration| {
            let file = File::options().write(true).open(place.file()).unwrap();
            file.set_modified(SystemTime::now() - age).unwrap();
        };
        let minute = Duration::from_secs(60);
        aged(MAX_AGE - minute);
        let (mut keeper, read) = Keeper::open(place.clone());
        assert_eq!(read.unwrap().as_deref(), Some("planted"));
        let written = || fs::metadata(place.file()).unwrap().modified().unwrap();
        let before = written();
        keeper.keep("planted").unwrap();
        assert_eq!(written(), before, "showing a draft made it new again");
        aged(MAX_AGE + minute);
        assert_eq!(shown(&place), None);
        assert!(!place.file().exists());
    }

    #[test]
    fn a_draft_an_older_build_kept_is_read() {
        let home = Home::new();
        let place = home.session();
        plant(
            &place,
            br#"{"schema_version":1,"session_id":"s","workspace_hash":"w","content":"older"}"#,
        );
        assert_eq!(shown(&place).as_deref(), Some("older"));
    }

    #[test]
    fn what_a_killed_write_left_does_not_stop_the_next_one() {
        let home = Home::new();
        let place = home.session();
        for name in ["", "draft.json"] {
            let stage = format!("{name}.draft.{}.tmp", std::process::id());
            fs::write(place.folder.join(stage), "half").unwrap();
        }
        let (mut keeper, _) = Keeper::open(place.clone());
        keeper.keep("words").unwrap();
        assert_eq!(shown(&place).as_deref(), Some("words"));
    }

    #[test]
    fn a_text_longer_than_a_composer_is_not_kept_and_the_one_before_it_stays() {
        let home = Home::new();
        let place = home.session();
        let (mut keeper, _) = Keeper::open(place.clone());
        keeper.keep("before").unwrap();
        assert!(keeper.keep(&"x".repeat(MAX_BYTES + 1)).is_err());
        assert_eq!(shown(&place).as_deref(), Some("before"));
    }

    #[test]
    fn two_texts_join_with_a_blank_line_and_one_alone_is_itself() {
        assert_eq!(join("kept", "typed"), "kept\n\ntyped");
        assert_eq!(join("kept", ""), "kept");
        assert_eq!(join("", "typed"), "typed");
    }
}
