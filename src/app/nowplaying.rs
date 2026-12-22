//! What is on the turntable right now, asked of Music and Spotify.
//!
//! Spindle deliberately uses Apple Events rather than a web API: it needs no
//! account, no OAuth redirect and no API key, and the data never leaves the
//! machine. The cost is one permission prompt per app, the first time.
//!
//! Both apps announce it when they start, stop or change track, and are
//! asked about it the moment they do. They say nothing when you scrub, so
//! they are also asked every few seconds. Whichever app is actually playing
//! wins, so there is nothing to configure.

use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::AnyObject;
use objc2::{msg_send, AnyThread};
use objc2_app_kit::{NSBitmapFormat, NSBitmapImageRep, NSColorSpaceModel, NSRunningApplication};
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleScript, NSAppleScriptErrorMessage, NSAppleScriptErrorNumber, NSData, NSDictionary,
    NSNumber, NSString,
};

use super::prefs;
use crate::log;
use crate::render::gpu::Image;
use crate::support::json::Json;

/// How often the apps are asked, until told otherwise.
const POLL_INTERVAL: f64 = 2.0;
/// What Music and Spotify call it when they start, stop or change track.
/// These go out to every app that cares to listen.
pub const ANNOUNCEMENTS: [&str; 2] = ["com.apple.Music.playerInfo", "com.spotify.client.PlaybackStateChanged"];
/// Covers are shown a few centimetres across; anything larger is wasted.
const ARTWORK_SIDE: u32 = 1024;
/// How many lyric lookups are remembered before the list is started again.
const REMEMBERED_LOOKUPS: usize = 256;
/// The lyrics database asks clients to identify themselves.
const USER_AGENT: &str = "Spindle (https://github.com/svviitzerland/spindle)";

// What is playing

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    AppleMusic,
    Spotify,
}

impl Source {
    pub fn display_name(self) -> &'static str {
        match self {
            Source::AppleMusic => "Music",
            Source::Spotify => "Spotify",
        }
    }

    pub fn bundle_id(self) -> &'static str {
        match self {
            Source::AppleMusic => "com.apple.Music",
            Source::Spotify => "com.spotify.client",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Source::AppleMusic => "appleMusic",
            Source::Spotify => "spotify",
        }
    }
}

#[derive(Clone, Debug)]
pub struct NowPlaying {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Seconds.
    pub duration: f64,
    /// Seconds, as of `sampled_at`.
    pub position: f64,
    pub is_playing: bool,
    pub source: Source,
    pub sampled_at: Instant,
}

impl NowPlaying {
    /// Identifies the record, not the moment. Used to decide when the sleeve
    /// needs redrawing and when to go and fetch new artwork.
    pub fn track_key(&self) -> String {
        format!("{}|{}|{}|{}", self.source.key(), self.artist, self.album, self.title)
    }

    /// Seconds into the track, carried forward from the last poll so the
    /// tonearm keeps creeping inward between samples instead of stepping.
    pub fn elapsed(&self) -> f64 {
        let drift = if self.is_playing { self.sampled_at.elapsed().as_secs_f64() } else { 0.0 };
        (self.position + drift).max(0.0).min(self.duration.max(0.0))
    }

    /// How far through the track, from 0 to 1.
    pub fn progress(&self) -> f64 {
        if self.duration > 0.0 {
            (self.elapsed() / self.duration).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

// Lyrics

/// Lyrics for the track on the platter.
///
/// Two shapes arrive here. Music keeps a plain text field against tracks in
/// your own library, with no timings in it at all. A lyrics database returns
/// LRC, where every line carries the moment it is sung. Timed lines are
/// followed exactly; untimed ones have to be estimated, and the difference
/// matters enough that it is recorded rather than hidden.
#[derive(Clone, Debug, PartialEq)]
pub struct Lyrics {
    /// Never empty.
    lines: Vec<Line>,
    /// The track these belong to, so a slow fetch never lands on a song that
    /// has already changed.
    track_key: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Seconds from the start of the track, when the source knows.
    pub time: Option<f64>,
    pub text: String,
}

impl Lyrics {
    /// None when there are no lines, so nothing downstream has to wonder
    /// what an empty set of lyrics should look like.
    pub fn new(lines: Vec<Line>, track_key: &str) -> Option<Lyrics> {
        (!lines.is_empty()).then(|| Lyrics { lines, track_key: track_key.to_string() })
    }

    /// Plain text, as Music stores it.
    pub fn from_text(text: &str, track_key: &str) -> Option<Lyrics> {
        let lines = text
            .split(['\n', '\r'])
            .map(|line| line.trim_matches([' ', '\t']))
            .filter(|line| !line.is_empty())
            .map(|line| Line { time: None, text: line.to_string() })
            .collect();
        Lyrics::new(lines, track_key)
    }

    /// LRC, as a lyrics database returns it.
    ///
    /// Lines look like `[01:23.45] text`, and one line can carry several
    /// timestamps when a refrain repeats, so each is emitted separately and
    /// the result sorted.
    pub fn from_lrc(lrc: &str, track_key: &str) -> Option<Lyrics> {
        let mut lines = Vec::new();
        for raw in lrc.lines() {
            let bytes = raw.as_bytes();
            let mut times = Vec::new();
            let mut text_start = 0;
            let mut at = 0;
            while at < bytes.len() {
                match lrc_stamp(&bytes[at..]) {
                    Some((seconds, length)) => {
                        times.push(seconds);
                        at += length;
                        text_start = at;
                    }
                    None => at += 1,
                }
            }
            // A stamp is ASCII from bracket to bracket, so its end is always
            // a character boundary.
            let text = raw[text_start..].trim_matches([' ', '\t']);
            if times.is_empty() || text.is_empty() {
                continue;
            }
            lines.extend(times.into_iter().map(|time| Line { time: Some(time), text: text.to_string() }));
        }
        lines.sort_by(|a, b| a.time.unwrap_or(0.0).total_cmp(&b.time.unwrap_or(0.0)));
        Lyrics::new(lines, track_key)
    }

    #[cfg(test)]
    fn lines(&self) -> &[Line] {
        &self.lines
    }

    pub fn track_key(&self) -> &str {
        &self.track_key
    }

    /// True when every line carries a timestamp.
    pub fn is_synced(&self) -> bool {
        self.lines.first().is_some_and(|line| line.time.is_some())
    }

    /// Which line is being sung.
    ///
    /// With timestamps this is exact. Without them it is the elapsed fraction
    /// mapped onto the line count, which follows a steady song well and a
    /// long intro badly.
    pub fn line_index(&self, elapsed: f64, duration: f64) -> usize {
        if self.lines.len() <= 1 {
            return 0;
        }
        if self.is_synced() {
            let mut index = 0;
            for (position, line) in self.lines.iter().enumerate() {
                match line.time {
                    Some(time) if time <= elapsed => index = position,
                    _ => break,
                }
            }
            return index;
        }
        if duration <= 0.0 || elapsed.is_nan() {
            return 0;
        }
        let progress = (elapsed / duration).clamp(0.0, 0.9999);
        ((progress * self.lines.len() as f64) as usize).min(self.lines.len() - 1)
    }

    /// The line being sung, with its neighbours for context.
    pub fn window(&self, elapsed: f64, duration: f64) -> (Option<&str>, &str, Option<&str>) {
        let index = self.line_index(elapsed, duration);
        let text = |i: usize| self.lines.get(i).map(|line| line.text.as_str());
        (index.checked_sub(1).and_then(text), text(index).unwrap_or(""), text(index + 1))
    }
}

/// Read one `[mm:ss]`, `[mm:ss.xx]` or `[mm:ss:xxx]` from the front of
/// `bytes`: the seconds it names and how many bytes it took.
fn lrc_stamp(bytes: &[u8]) -> Option<(f64, usize)> {
    fn digits(bytes: &[u8], at: usize, most: usize) -> usize {
        bytes[at.min(bytes.len())..].iter().take(most).take_while(|b| b.is_ascii_digit()).count()
    }
    fn number(bytes: &[u8]) -> f64 {
        bytes.iter().fold(0.0, |sum, b| sum * 10.0 + f64::from(b - b'0'))
    }

    if bytes.first() != Some(&b'[') {
        return None;
    }
    let mut at = 1;
    let minutes = digits(bytes, at, 3);
    if minutes == 0 || bytes.get(at + minutes) != Some(&b':') {
        return None;
    }
    let mut seconds = number(&bytes[at..at + minutes]) * 60.0;
    at += minutes + 1;

    // Exactly two: a third digit here means this is not a timestamp.
    if digits(bytes, at, 3) != 2 {
        return None;
    }
    seconds += number(&bytes[at..at + 2]);
    at += 2;

    if matches!(bytes.get(at), Some(b'.' | b':')) {
        // Hundredths or thousandths, depending on the file.
        let fraction = digits(bytes, at + 1, 3);
        if fraction > 0 && bytes.get(at + 1 + fraction) == Some(&b']') {
            seconds += number(&bytes[at + 1..at + 1 + fraction]) / 10f64.powi(fraction as i32);
            return Some((seconds, at + 2 + fraction));
        }
        return None;
    }
    (bytes.get(at) == Some(&b']')).then_some((seconds, at + 1))
}

// The monitor

pub enum Event {
    /// A different record, or the same one starting or stopping.
    Changed(Option<NowPlaying>),
    /// Cover art for the record just reported. None when it has none.
    Artwork(Option<Image>),
    /// None when the track has no lyrics and when the source cannot supply
    /// them at all.
    Lyrics(Option<Lyrics>),
    /// macOS refused the Apple Events permission. Sent once per source.
    Denied(Source),
}

/// Polls the music apps on a thread of its own and queues what changed.
pub struct Monitor {
    shared: Arc<Shared>,
}

struct Shared {
    control: Mutex<Control>,
    wake: Condvar,
    events: Mutex<Vec<Event>>,
    latest: Mutex<Option<NowPlaying>>,
    /// Called whenever there is an event to collect.
    nudge: fn(),
}

impl Shared {
    fn tell(&self, event: Event) {
        lock(&self.events).push(event);
        (self.nudge)();
    }
}

/// What the main thread has asked for since the worker last looked.
struct Control {
    interval: f64,
    poll_now: bool,
    forget_track: bool,
    clear_denials: bool,
    lookup: bool,
    stop: bool,
}

/// A panic on the other side of a lock is no reason to take this side down
/// too: everything guarded here is valid whenever it is unlocked.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Monitor {
    /// Start polling. `nudge` is called, on another thread, whenever there
    /// is something to `drain`.
    pub fn start(nudge: fn()) -> Monitor {
        let shared = Arc::new(Shared {
            control: Mutex::new(Control {
                interval: POLL_INTERVAL,
                poll_now: false,
                forget_track: false,
                clear_denials: false,
                lookup: false,
                stop: false,
            }),
            wake: Condvar::new(),
            events: Mutex::new(Vec::new()),
            latest: Mutex::new(None),
            nudge,
        });
        let worker = shared.clone();
        let spawned = std::thread::Builder::new().name("spindle-nowplaying".to_string()).spawn(move || run(&worker));
        if let Err(error) = spawned {
            log::warn(&format!("could not start the now-playing thread: {error}"));
        }
        Monitor { shared }
    }

    /// Everything that has happened since the last call. Never blocks.
    pub fn drain(&self) -> Vec<Event> {
        std::mem::take(&mut *lock(&self.shared.events))
    }

    /// The most recent sample, refreshed on every poll whether or not it
    /// produced an event, so the position can be read without one.
    pub fn latest(&self) -> Option<NowPlaying> {
        lock(&self.shared.latest).clone()
    }

    /// How often to ask. Takes effect at once: the wait in progress is cut
    /// short or stretched to the new figure.
    pub fn set_interval(&self, seconds: f64) {
        let seconds = if seconds.is_finite() { seconds.clamp(0.25, 3600.0) } else { POLL_INTERVAL };
        lock(&self.shared.control).interval = seconds;
        self.shared.wake.notify_all();
    }

    /// Ask now rather than when the time comes.
    pub fn look(&self) {
        lock(&self.shared.control).poll_now = true;
        self.shared.wake.notify_all();
    }

    /// Forget the last track and poll now, so the record, its artwork and
    /// its lyrics are all reported again.
    pub fn refresh(&self) {
        let mut control = lock(&self.shared.control);
        control.forget_track = true;
        control.poll_now = true;
        drop(control);
        self.shared.wake.notify_all();
    }

    /// Called after the user grants permission in System Settings.
    pub fn clear_denials(&self) {
        lock(&self.shared.control).clear_denials = true;
        self.refresh();
    }

    /// Whether to look lyrics up by name when the app has none of its own.
    /// Owned by preferences; the monitor is told rather than asking.
    pub fn set_lookup(&self, on: bool) {
        lock(&self.shared.control).lookup = on;
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        lock(&self.shared.control).stop = true;
        self.shared.wake.notify_all();
    }
}

fn run(shared: &Shared) {
    let mut worker = Worker::new();
    loop {
        {
            let mut control = lock(&shared.control);
            if control.stop {
                return;
            }
            control.poll_now = false;
            if std::mem::take(&mut control.forget_track) {
                worker.last_key = None;
            }
            if std::mem::take(&mut control.clear_denials) {
                worker.denied.clear();
            }
            worker.lookup = control.lookup;
        }

        // Every poll makes a handful of short-lived Objective-C objects, and
        // a thread like this one has no pool of its own to put them in.
        autoreleasepool(|_| worker.poll(shared));

        let polled = Instant::now();
        let mut control = lock(&shared.control);
        loop {
            if control.stop {
                return;
            }
            if control.poll_now {
                break;
            }
            let wait = Duration::from_secs_f64(control.interval).saturating_sub(polled.elapsed());
            if wait.is_zero() {
                break;
            }
            control = shared.wake.wait_timeout(control, wait).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
    }
}

/// Everything that lives on the polling thread. NSAppleScript is not
/// thread-safe, so the scripts are made, kept and run here and nowhere else.
struct Worker {
    scripts: HashMap<&'static str, Retained<NSAppleScript>>,
    /// Sources that said no. They are not asked again until told to.
    denied: HashSet<Source>,
    /// The track last reported. The outer None means nothing has been
    /// reported yet, or it was forgotten on request, so the next poll
    /// reports whatever it finds, even silence.
    last_key: Option<Option<String>>,
    was_playing: Option<bool>,
    lookup: bool,
    /// One result per track, so a song is never looked up twice. "Nobody
    /// has transcribed this" is a result too; "the network was down" is not.
    looked_up: HashMap<String, Option<Lyrics>>,
}

/// Why a script produced nothing.
#[derive(Debug)]
enum ScriptError {
    Compile(String),
    Run(String),
}

impl ScriptError {
    fn describe(&self) -> String {
        match self {
            ScriptError::Compile(message) => format!("compile failed: {message}"),
            ScriptError::Run(message) => format!("execution failed: {message}"),
        }
    }

    /// Whether the failure means "the user said no to automation".
    fn is_denial(&self) -> bool {
        // -1743 is errAEEventNotPermitted.
        matches!(self, ScriptError::Run(message) if message.contains("-1743") || message.contains("Not authorized"))
    }
}

const MUSIC_STATE: &str = r#"tell application id "com.apple.Music"
    if player state is stopped then return "stopped"
    set t to current track
    return (name of t) & "\n" & (artist of t) & "\n" & (album of t) & "\n" ¬
        & ((duration of t) as text) & "\n" & ((player position) as text) & "\n" ¬
        & ((player state) as text)
end tell"#;

const MUSIC_ARTWORK: &str = r#"tell application id "com.apple.Music"
    if player state is stopped then return missing value
    set t to current track
    if (count of artworks of t) is 0 then return missing value
    return raw data of artwork 1 of t
end tell"#;

const MUSIC_LYRICS: &str = r#"tell application id "com.apple.Music"
    if player state is stopped then return ""
    return lyrics of current track
end tell"#;

const SPOTIFY_STATE: &str = r#"tell application id "com.spotify.client"
    if player state is stopped then return "stopped"
    set t to current track
    return (name of t) & "\n" & (artist of t) & "\n" & (album of t) & "\n" ¬
        & ((duration of t) as text) & "\n" & ((player position) as text) & "\n" ¬
        & ((player state) as text)
end tell"#;

const SPOTIFY_ARTWORK: &str = r#"tell application id "com.spotify.client"
    if player state is stopped then return ""
    return artwork url of current track
end tell"#;

/// The order they are asked in.
const SOURCES: [Source; 2] = [Source::AppleMusic, Source::Spotify];

impl Worker {
    fn new() -> Worker {
        Worker {
            scripts: HashMap::new(),
            denied: HashSet::new(),
            last_key: None,
            was_playing: None,
            lookup: false,
            looked_up: HashMap::new(),
        }
    }

    fn poll(&mut self, shared: &Shared) {
        let playing = self.read_current(shared);
        *lock(&shared.latest) = playing.clone();

        let key = playing.as_ref().map(NowPlaying::track_key);
        let is_playing = playing.as_ref().map(|p| p.is_playing);

        if self.last_key.as_ref() != Some(&key) {
            self.last_key = Some(key);
            self.was_playing = is_playing;
            // Each is sent as soon as it is known, so a slow cover or a slow
            // lookup does not hold back the news that the record changed.
            shared.tell(Event::Changed(playing.clone()));
            let artwork = playing.as_ref().and_then(|p| self.read_artwork(p.source, shared));
            shared.tell(Event::Artwork(artwork));
            let lyrics = playing.as_ref().and_then(|p| self.read_lyrics(p, shared));
            shared.tell(Event::Lyrics(lyrics));
        } else if self.was_playing != is_playing {
            // Same record, but it started or stopped.
            self.was_playing = is_playing;
            shared.tell(Event::Changed(playing));
        }
    }

    /// Ask each candidate in turn; the first one actually playing wins, and
    /// a paused app is remembered as a fallback so the sleeve does not
    /// vanish the moment you hit pause.
    fn read_current(&mut self, shared: &Shared) -> Option<NowPlaying> {
        let mut paused = None;
        for source in SOURCES {
            if self.denied.contains(&source) {
                continue;
            }
            match self.fetch(source) {
                Ok(Some(state)) if state.is_playing => return Some(state),
                Ok(Some(state)) => {
                    paused.get_or_insert(state);
                }
                Ok(None) => {}
                Err(error) => self.note(&error, source, shared),
            }
        }
        paused
    }

    /// None when the app is closed or stopped, which is not an error.
    fn fetch(&mut self, source: Source) -> Result<Option<NowPlaying>, ScriptError> {
        if !is_running(source) {
            return Ok(None);
        }
        let result = match source {
            Source::AppleMusic => self.run_script("music.state", MUSIC_STATE)?,
            Source::Spotify => self.run_script("spotify.state", SPOTIFY_STATE)?,
        };
        let sampled_at = Instant::now();
        let Some(text) = result.stringValue().map(|s| s.to_string()) else { return Ok(None) };
        if text == "stopped" {
            return Ok(None);
        }
        let fields: Vec<&str> = text.split('\n').collect();
        if fields.len() < 6 {
            return Ok(None);
        }
        let duration = applescript_number(fields[3]).unwrap_or(0.0);
        Ok(Some(NowPlaying {
            title: fields[0].to_string(),
            artist: fields[1].to_string(),
            album: fields[2].to_string(),
            duration: match source {
                Source::AppleMusic => duration,
                // Spotify reports track length in milliseconds.
                Source::Spotify => duration / 1000.0,
            },
            position: applescript_number(fields[4]).unwrap_or(0.0),
            is_playing: fields[5].to_lowercase().contains("playing"),
            source,
            sampled_at,
        }))
    }

    fn read_artwork(&mut self, source: Source, shared: &Shared) -> Option<Image> {
        let bytes = match self.artwork_bytes(source) {
            Ok(bytes) => bytes?,
            Err(error) => {
                self.note(&error, source, shared);
                return None;
            }
        };
        decode_image(&bytes).map(|image| square(image, ARTWORK_SIDE))
    }

    fn artwork_bytes(&mut self, source: Source) -> Result<Option<Vec<u8>>, ScriptError> {
        if !is_running(source) {
            return Ok(None);
        }
        match source {
            // Music hands over raw image bytes, so nothing touches the
            // network. Depending on the file they are TIFF, JPEG or PNG; the
            // decoder sniffs all three, so the descriptor type is not needed.
            Source::AppleMusic => {
                let result = self.run_script("music.artwork", MUSIC_ARTWORK)?;
                let data: Option<Retained<NSData>> = unsafe { msg_send![&*result, data] };
                Ok(data.map(|d| d.to_vec()).filter(|bytes| !bytes.is_empty()))
            }
            // Spotify exposes the cover as an https URL, so it arrives over
            // the network, and only from the address Spotify itself gave.
            Source::Spotify => {
                let result = self.run_script("spotify.artwork", SPOTIFY_ARTWORK)?;
                let url = result.stringValue().map(|s| s.to_string()).unwrap_or_default();
                Ok(download(url.trim()))
            }
        }
    }

    fn read_lyrics(&mut self, playing: &NowPlaying, shared: &Shared) -> Option<Lyrics> {
        let key = playing.track_key();

        // What the app itself holds, which costs nothing and leaves the
        // machine untouched. Only Music has any: Spotify's scripting
        // interface has no lyrics in it at all, so it is not even asked.
        if playing.source == Source::AppleMusic && is_running(playing.source) {
            match self.run_script("music.lyrics", MUSIC_LYRICS) {
                Ok(result) => {
                    let text = result.stringValue().map(|s| s.to_string()).unwrap_or_default();
                    if let Some(local) = Lyrics::from_text(&text, &key) {
                        return Some(local);
                    }
                }
                Err(error) => self.note(&error, playing.source, shared),
            }
        }

        // Then, only if asked, look them up by name. This is where Spotify
        // gets lyrics at all, and where anything gets timed ones.
        if !self.lookup {
            return None;
        }
        if let Some(hit) = self.looked_up.get(&key) {
            return hit.clone();
        }
        let found = match look_up(playing) {
            Lookup::Found(lyrics) => Some(lyrics),
            Lookup::Absent => None,
            // Not an answer, so not remembered: the next time this record
            // goes on, the network may be back.
            Lookup::Failed => return None,
        };
        // A wallpaper runs for weeks. Starting over now and then costs one
        // repeated request; never starting over costs memory for ever.
        if self.looked_up.len() >= REMEMBERED_LOOKUPS {
            self.looked_up.clear();
        }
        self.looked_up.insert(key, found.clone());
        found
    }

    /// Execute `source`, reusing the compiled script across polls.
    fn run_script(
        &mut self,
        name: &'static str,
        source: &str,
    ) -> Result<Retained<NSAppleEventDescriptor>, ScriptError> {
        type ErrorInfo = Option<Retained<NSDictionary<NSString, AnyObject>>>;

        let script = match self.scripts.get(name) {
            Some(script) => script.clone(),
            None => {
                let fresh = NSAppleScript::initWithSource(NSAppleScript::alloc(), &NSString::from_str(source))
                    .ok_or_else(|| ScriptError::Compile(name.to_string()))?;
                let mut info: ErrorInfo = None;
                if !unsafe { fresh.compileAndReturnError(Some(&mut info)) } {
                    return Err(ScriptError::Compile(describe(info.as_deref())));
                }
                self.scripts.insert(name, fresh.clone());
                fresh
            }
        };

        // Sent by hand because the result is nil when the script fails,
        // which the generated binding does not allow for.
        let mut info: ErrorInfo = None;
        let result: Option<Retained<NSAppleEventDescriptor>> =
            unsafe { msg_send![&*script, executeAndReturnError: &mut info] };
        match (result, info) {
            (Some(result), None) => Ok(result),
            (_, info) => Err(ScriptError::Run(describe(info.as_deref()))),
        }
    }

    /// Log once per source, and stop pestering an app that said no.
    fn note(&mut self, error: &ScriptError, source: Source, shared: &Shared) {
        if error.is_denial() {
            if self.denied.insert(source) {
                log::warn(&format!("automation denied for {}: {}", source.display_name(), error.describe()));
                shared.tell(Event::Denied(source));
            }
        } else {
            log::warn(&format!("{}: {}", source.display_name(), error.describe()));
        }
    }
}

/// True when the app is already open. Checked through the workspace rather
/// than AppleScript, because `tell application "Spotify"` would launch
/// Spotify, and a wallpaper has no business doing that.
fn is_running(source: Source) -> bool {
    let id = NSString::from_str(source.bundle_id());
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&id).count() > 0
}

fn describe(info: Option<&NSDictionary<NSString, AnyObject>>) -> String {
    let Some(info) = info else { return "unknown".to_string() };
    let message = info
        .objectForKey(unsafe { NSAppleScriptErrorMessage })
        .and_then(|object| object.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let number = info
        .objectForKey(unsafe { NSAppleScriptErrorNumber })
        .and_then(|object| object.downcast::<NSNumber>().ok())
        .map(|n| n.as_i64());
    match number {
        Some(number) => format!("{message} ({number})"),
        None => message,
    }
}

/// Read a number out of an AppleScript result.
///
/// AppleScript formats reals with the system's decimal separator, so on a
/// machine set to a comma locale `player position` comes back as "12,345"
/// and a plain parse refuses it. That silently became zero, which pinned the
/// tonearm to the lead-in groove and held lyrics on the first line forever.
fn applescript_number(text: &str) -> Option<f64> {
    text.trim().replace(',', ".").parse().ok().filter(|n: &f64| n.is_finite())
}

// The network

/// Fetch a cover. Refuses anything that is not https, on the way out and at
/// every redirect.
fn download(url: &str) -> Option<Vec<u8>> {
    if !url.starts_with("https://") {
        return None;
    }
    let output = Command::new("/usr/bin/curl")
        .args(["-s", "-L", "-m", "8", "--proto", "=https", "--proto-redir", "=https", "--max-filesize", "33554432", "--"])
        .arg(url)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    (output.status.success() && !output.stdout.is_empty()).then_some(output.stdout)
}

/// How a lookup ended. The difference between the last two is whether it is
/// worth asking again.
#[derive(Debug, PartialEq)]
enum Lookup {
    Found(Lyrics),
    /// The database answered, and has no words for this track.
    Absent,
    /// No usable answer: offline, a timeout, a server error.
    Failed,
}

/// Look lyrics up by name.
///
/// Spotify exposes no lyrics at all, and Music only has whatever happens to
/// be stored against a track in your own library, which for most of them is
/// nothing. The menu-bar lyrics apps people compare this to are not reading
/// Spotify either: they take the title and artist from it and look the words
/// up in a lyrics database. That is what this does.
///
/// LRCLIB is used because it is free, needs no key or account, and returns
/// LRC with a timestamp on every line, so the display follows the song
/// properly instead of guessing from elapsed time.
///
/// This is the one part of Spindle that sends anything anywhere. What leaves
/// the machine is the title, artist, album and length of the track, which is
/// enough to identify it.
fn look_up(playing: &NowPlaying) -> Lookup {
    let endpoint = prefs::lyrics_endpoint();
    if !(endpoint.starts_with("https://") || endpoint.starts_with("http://")) {
        log::warn("lyrics lookup: the endpoint is not an http address");
        return Lookup::Failed;
    }
    let duration = if playing.duration.is_finite() { playing.duration.round().max(0.0) as u64 } else { 0 };

    let output = Command::new("/usr/bin/curl")
        .args(["-s", "-m", "8", "-A", USER_AGENT, "--get"])
        .args(["--data-urlencode", &format!("track_name={}", playing.title)])
        .args(["--data-urlencode", &format!("artist_name={}", playing.artist)])
        .args(["--data-urlencode", &format!("album_name={}", playing.album)])
        .args(["--data-urlencode", &format!("duration={duration}")])
        .args(["-w", "\n%{http_code}", "--"])
        .arg(&endpoint)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let Ok(output) = output else { return Lookup::Failed };

    // The status is the last line, after whatever the body was.
    let reply = String::from_utf8_lossy(&output.stdout);
    let Some((body, status)) = reply.rsplit_once('\n') else { return Lookup::Failed };
    match status.trim() {
        "200" => read_record(body, &playing.track_key()),
        // Nobody has transcribed this one.
        "404" => Lookup::Absent,
        "000" => {
            log::warn("lyrics lookup failed: no reply");
            Lookup::Failed
        }
        other => {
            log::warn(&format!("lyrics lookup: HTTP {other}"));
            Lookup::Failed
        }
    }
}

/// What the database said about one track.
fn read_record(body: &str, track_key: &str) -> Lookup {
    let Some(record) = Json::parse(body) else { return Lookup::Failed };
    if record.bool("instrumental") == Some(true) {
        return Lookup::Absent;
    }
    // Timed lines whenever they exist; plain text is the fallback.
    let synced = record.str("syncedLyrics").and_then(|synced| Lyrics::from_lrc(synced, track_key));
    match synced.or_else(|| record.str("plainLyrics").and_then(|plain| Lyrics::from_text(plain, track_key))) {
        Some(lyrics) => Lookup::Found(lyrics),
        None => Lookup::Absent,
    }
}

// Pictures

/// Decode TIFF, JPEG, PNG or anything else the system reads into plain RGBA.
///
/// Only the layouts that covers and labels actually come in are handled:
/// eight bits a channel, interleaved, grey or RGB, with or without alpha.
/// Anything else is None rather than a guess.
pub fn decode_image(bytes: &[u8]) -> Option<Image> {
    if bytes.is_empty() {
        return None;
    }
    autoreleasepool(|_| {
        let rep = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(bytes))?;

        let format = rep.bitmapFormat();
        if rep.isPlanar() || rep.bitsPerSample() != 8 || format.contains(NSBitmapFormat::FloatingPointSamples) {
            return None;
        }
        let model = rep.colorSpace().colorSpaceModel();
        let grey = model == NSColorSpaceModel::Gray;
        if !grey && model != NSColorSpaceModel::RGB {
            return None;
        }

        let (w, h) = (usize::try_from(rep.pixelsWide()).ok()?, usize::try_from(rep.pixelsHigh()).ok()?);
        let samples = rep.samplesPerPixel();
        let step = match rep.bitsPerPixel() {
            8 => 1,
            16 => 2,
            24 => 3,
            32 => 4,
            _ => return None,
        };
        let stride = usize::try_from(rep.bytesPerRow()).ok()?;
        if w == 0 || h == 0 || w > 16384 || h > 16384 || stride < w * step {
            return None;
        }

        let alpha_first = format.contains(NSBitmapFormat::AlphaFirst);
        let has_alpha = rep.hasAlpha();
        let premultiplied = has_alpha && !format.contains(NSBitmapFormat::AlphaNonpremultiplied);
        let reversed = step == 4 && format.contains(NSBitmapFormat::ThirtyTwoBitLittleEndian);
        let lead = usize::from(alpha_first);
        let layout = match (grey, samples, step) {
            (true, 1, 1) | (true, 2, 2) | (false, 3, 3) | (false, 3, 4) | (false, 4, 4) => (samples, step),
            _ => return None,
        };
        let carries_alpha = has_alpha && matches!(layout, (2, 2) | (4, 4));
        // An alpha-first pixel has a byte in front of the colour whether it
        // is real alpha or only padding.
        let colour = if step > if grey { 1 } else { 3 } { lead } else { 0 };

        let data = rep.bitmapData();
        if data.is_null() {
            return None;
        }
        // The rep owns the buffer and outlives this borrow; the last row is
        // only promised to hold the pixels, not the full stride.
        let buffer = unsafe { std::slice::from_raw_parts(data, stride * (h - 1) + w * step) };

        let mut rgba = Vec::with_capacity(w * h * 4);
        for row in buffer.chunks(stride).take(h) {
            for pixel in row[..w * step].chunks_exact(step) {
                let mut p = [0u8; 4];
                p[..step].copy_from_slice(pixel);
                if reversed {
                    p.reverse();
                }
                let (mut r, mut g, mut b) = if grey {
                    (p[colour], p[colour], p[colour])
                } else {
                    (p[colour], p[colour + 1], p[colour + 2])
                };
                let a = match (carries_alpha, alpha_first) {
                    (false, _) => 255,
                    (true, true) => p[0],
                    (true, false) => p[step - 1],
                };
                if premultiplied && carries_alpha && a != 255 && a != 0 {
                    let straight = |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
                    (r, g, b) = (straight(r), straight(g), straight(b));
                }
                rgba.extend_from_slice(&[r, g, b, a]);
            }
        }
        Some(Image { w: w as u32, h: h as u32, rgba })
    })
}

/// Crop to the centre square and average down by a whole factor until the
/// side is at most `max_side`. A whole factor keeps every output pixel the
/// mean of the same number of input pixels, which is all a cover needs.
pub fn square(image: Image, max_side: u32) -> Image {
    let side = image.w.min(image.h);
    if side == 0 || max_side == 0 || image.rgba.len() < (image.w as usize) * (image.h as usize) * 4 {
        return image;
    }
    let factor = side.div_ceil(max_side).max(1);
    if factor == 1 && image.w == image.h {
        return image;
    }
    let out = (side / factor) as usize;
    let factor = factor as usize;
    let (w, h) = (image.w as usize, image.h as usize);
    let (x0, y0) = ((w - out * factor) / 2, (h - out * factor) / 2);
    let area = (factor * factor) as u32;

    let mut rgba = Vec::with_capacity(out * out * 4);
    for y in 0..out {
        for x in 0..out {
            let mut sum = [0u32; 4];
            for dy in 0..factor {
                let start = ((y0 + y * factor + dy) * w + x0 + x * factor) * 4;
                for pixel in image.rgba[start..start + factor * 4].chunks_exact(4) {
                    for (total, channel) in sum.iter_mut().zip(pixel) {
                        *total += u32::from(*channel);
                    }
                }
            }
            rgba.extend(sum.map(|total| ((total + area / 2) / area) as u8));
        }
    }
    Image { w: out as u32, h: out as u32, rgba }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32, color: png::ColorType, pixels: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, w, h);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(pixels).unwrap();
        writer.finish().unwrap();
        bytes
    }

    #[test]
    fn comma_decimals() {
        assert_eq!(applescript_number("12,345"), Some(12.345));
        assert_eq!(applescript_number("200.5"), Some(200.5));
        assert_eq!(applescript_number("x"), None);
    }

    #[test]
    fn lrc() {
        let text = "[ar: someone]\n[00:12.50] second\n[00:01.5][01:00:250] refrain \n[00:05]\n[1:2.3] bad\nplain\n[100:00] far";
        let lyrics = Lyrics::from_lrc(text, "k").unwrap();
        let got: Vec<(f64, &str)> = lyrics.lines().iter().map(|l| (l.time.unwrap(), l.text.as_str())).collect();
        assert_eq!(got, [(1.5, "refrain"), (12.5, "second"), (60.25, "refrain"), (6000.0, "far")]);
        assert!(lyrics.is_synced());
        assert_eq!(lyrics.line_index(0.0, 0.0), 0);
        assert_eq!(lyrics.line_index(13.0, 0.0), 1);
        assert_eq!(lyrics.window(70.0, 0.0), (Some("second"), "refrain", Some("far")));
        assert!(Lyrics::from_lrc("nothing timed", "k").is_none());
    }

    #[test]
    fn records() {
        let timed = r#"{"instrumental":false,"plainLyrics":"one\ntwo","syncedLyrics":"[00:01.00] one\n[00:02.00] two"}"#;
        let Lookup::Found(lyrics) = read_record(timed, "k") else { panic!("expected lyrics") };
        assert!(lyrics.is_synced());
        assert_eq!(lyrics.track_key(), "k");

        let plain = r#"{"instrumental":false,"plainLyrics":"one\ntwo","syncedLyrics":null}"#;
        assert!(matches!(read_record(plain, "k"), Lookup::Found(l) if !l.is_synced()));

        assert_eq!(read_record(r#"{"instrumental":true,"plainLyrics":"la"}"#, "k"), Lookup::Absent);
        assert_eq!(read_record(r#"{"plainLyrics":""}"#, "k"), Lookup::Absent);
        // Half a reply is not the same as being told there is nothing.
        assert_eq!(read_record("<html>bad gateway", "k"), Lookup::Failed);
    }

    #[test]
    fn plain() {
        let lyrics = Lyrics::from_text("one\r\n\r\n  two \rthree\n", "k").unwrap();
        assert_eq!(lyrics.lines().len(), 3);
        assert!(!lyrics.is_synced());
        assert_eq!(lyrics.line_index(50.0, 100.0), 1);
        assert_eq!(lyrics.line_index(500.0, 100.0), 2);
        assert_eq!(lyrics.window(0.0, 100.0), (None, "one", Some("two")));
        assert!(Lyrics::from_text(" \n", "k").is_none());
    }

    #[test]
    fn decodes_rgb_grey_and_alpha() {
        let rgb = decode_image(&png(2, 1, png::ColorType::Rgb, &[255, 0, 0, 0, 0, 255])).unwrap();
        assert_eq!((rgb.w, rgb.h), (2, 1));
        assert_eq!(rgb.rgba, [255, 0, 0, 255, 0, 0, 255, 255]);

        let grey = decode_image(&png(1, 2, png::ColorType::Grayscale, &[0, 255])).unwrap();
        assert_eq!((grey.w, grey.h), (1, 2));
        assert_eq!(grey.rgba, [0, 0, 0, 255, 255, 255, 255, 255]);

        let alpha = decode_image(&png(2, 1, png::ColorType::Rgba, &[200, 100, 50, 128, 0, 255, 0, 255])).unwrap();
        assert_eq!(&alpha.rgba[4..], [0, 255, 0, 255]);
        assert_eq!(alpha.rgba[3], 128);
        // Through premultiplication and back, so within a step or two.
        for (got, want) in alpha.rgba[..3].iter().zip([200i32, 100, 50]) {
            assert!((i32::from(*got) - want).abs() <= 2, "{:?}", &alpha.rgba[..4]);
        }

        assert!(decode_image(b"not a picture").is_none());
        assert!(decode_image(&[]).is_none());
    }

    #[test]
    fn squares() {
        // 6 by 4, left third black, the rest white: the centre 4 by 4 is one
        // black column and three white.
        let mut rgba = Vec::new();
        for _ in 0..4 {
            for x in 0..6 {
                let v = if x < 2 { 0 } else { 255 };
                rgba.extend([v, v, v, 255]);
            }
        }
        let out = square(Image { w: 6, h: 4, rgba }, 2);
        assert_eq!((out.w, out.h), (2, 2));
        assert_eq!(out.rgba, [128, 128, 128, 255, 255, 255, 255, 255, 128, 128, 128, 255, 255, 255, 255, 255]);

        let same = square(Image::solid(8, 8, [1, 2, 3, 4]), 1024);
        assert_eq!((same.w, same.h), (8, 8));
    }

    #[test]
    fn scripts_run_and_fail() {
        let mut worker = Worker::new();
        for _ in 0..2 {
            let result = worker.run_script("test.join", "return \"a\" & \"\\n\" & ((1.5) as text)").unwrap();
            let text = result.stringValue().unwrap().to_string();
            let fields: Vec<&str> = text.split('\n').collect();
            assert_eq!(fields[0], "a");
            assert_eq!(applescript_number(fields[1]), Some(1.5));
        }
        assert_eq!(worker.scripts.len(), 1);

        let denied = worker.run_script("test.denied", "error \"Not authorized to send Apple events\" number -1743");
        let Err(error) = denied else { panic!("expected a failure") };
        assert!(error.is_denial(), "{}", error.describe());

        let other = worker.run_script("test.other", "error \"boom\" number -600");
        assert!(matches!(&other, Err(e) if !e.is_denial()));
        assert!(matches!(worker.run_script("test.syntax", "tell tell"), Err(ScriptError::Compile(_))));
    }

    #[test]
    fn monitor_reports_and_stops() {
        // Only meaningful, and only silent, when neither app is open: with
        // one running this would ask for permission to control it.
        if SOURCES.into_iter().any(is_running) {
            return;
        }
        let monitor = Monitor::start(|| {});
        monitor.set_interval(30.0);
        std::thread::sleep(Duration::from_millis(600));
        let first = monitor.drain();
        assert!(matches!(first[..], [Event::Changed(None), Event::Artwork(None), Event::Lyrics(None)]));
        assert!(monitor.latest().is_none());
        std::thread::sleep(Duration::from_millis(300));
        assert!(monitor.drain().is_empty());
        monitor.refresh();
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(monitor.drain().len(), 3);
    }
}
