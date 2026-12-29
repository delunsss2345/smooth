//! What is playing, from whichever app plays it: MPRIS on the session bus.
use super::dbus::{is_path, Arg, Bus, Connection, Value};
use crate::image::Pixels;
use crate::Post;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Track {
    pub app: String,
    pub title: String,
    pub artist: String,
    pub cover: Option<Arc<Pixels>>,
    pub playing: bool,
    /// Seconds at the moment `at`.
    pub position: f64,
    pub duration: f64,
    pub at: Instant,
    pub can_next: bool,
    pub can_prev: bool,
    pub can_seek: bool,
    /// Its place among all that offer something to play, and how many these are.
    pub source: Option<usize>,
    pub sources: usize,
}
impl Track {
    pub fn now(&self) -> f64 {
        let p = self.position + if self.playing { self.at.elapsed().as_secs_f64() } else { 0.0 };
        if self.duration > 0.0 {
            p.min(self.duration)
        } else {
            p
        }
    }
}
impl PartialEq for Track {
    fn eq(&self, o: &Self) -> bool {
        let same_cover = match (&self.cover, &o.cover) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        same_cover
            && (&self.app, &self.title, &self.artist, self.playing, self.duration, self.can_next, self.can_prev, self.can_seek)
                == (&o.app, &o.title, &o.artist, o.playing, o.duration, o.can_next, o.can_prev, o.can_seek)
            && (self.source, self.sources) == (o.source, o.sources)
            && (self.now() - o.now()).abs() < 1.5
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cmd {
    /// Players came or went; look again.
    Sessions,
    /// Something about the current one changed.
    Changed,
    /// Title or cover changed.
    Song,
    Toggle,
    Next,
    Prev,
    Seek(f64),
    /// Follow the one in this place.
    Source(usize),
    Players,
    Preview(u64, Button),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Button {
    Previous,
    Play,
    Pause,
    Next,
}

/// Window previews need only the transport state, even for players that are not current.
#[derive(Clone, Debug, PartialEq)]
pub struct Player {
    pub key: u64,
    pub app: String,
    pub playing: bool,
    pub can_play_pause: bool,
    pub can_prev: bool,
    pub can_next: bool,
}

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const DAEMON: &str = "org.freedesktop.DBus";
const DAEMON_PATH: &str = "/org/freedesktop/DBus";
const NO_TRACK: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";
const MATCHES: [&str; 3] = [
    "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0namespace='org.mpris.MediaPlayer2'",
    "type='signal',path='/org/mpris/MediaPlayer2',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
    "type='signal',path='/org/mpris/MediaPlayer2',interface='org.mpris.MediaPlayer2.Player',member='Seeked'",
];
/// Players announce one change in several signals.
const SETTLE: Duration = Duration::from_millis(40);
/// A length beyond this is how some say that a live stream has no end.
const ENDLESS: i64 = 100 * 24 * 3600 * 1_000_000;

/// What a player says of itself. Times are in microseconds, as MPRIS has them.
#[derive(Clone, Debug, Default, PartialEq)]
struct Status {
    playing: bool,
    title: String,
    artist: String,
    id: String,
    position: i64,
    length: i64,
    can_play: bool,
    can_pause: bool,
    can_next: bool,
    can_prev: bool,
    can_seek: bool,
}

/// From all the properties of the `Player` interface.
fn status(all: &Value) -> Status {
    let flag = |key: &str| all.get(key).and_then(Value::flag);
    // Only one that says it cannot be controlled is taken at that word.
    let control = flag("CanControl") != Some(false);
    let can = |key: &str| control && flag(key) == Some(true);
    let meta = |key: &str| all.get("Metadata").and_then(|m| m.get(key));
    let text = |key: &str| meta(key).and_then(Value::text).unwrap_or_default().to_string();
    // The spec asks for a list, and some send one name.
    let artist = meta("xesam:artist").map_or(String::new(), |a| match a.text() {
        Some(one) => one.to_string(),
        None => a.items().iter().filter_map(Value::text).collect::<Vec<_>>().join(", "),
    });
    Status {
        playing: all.get("PlaybackStatus").and_then(Value::text) == Some("Playing"),
        title: text("xesam:title"),
        artist,
        id: text("mpris:trackid"),
        position: all.get("Position").and_then(Value::int).unwrap_or(0).max(0),
        length: meta("mpris:length").and_then(Value::int).filter(|l| (1..ENDLESS).contains(l)).unwrap_or(0),
        can_play: can("CanPlay"),
        can_pause: can("CanPause"),
        can_next: can("CanGoNext"),
        can_prev: can("CanGoPrevious"),
        can_seek: can("CanSeek"),
    }
}

/// `playerctld` only repeats whichever player it follows.
fn is_player(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|n| n != "playerctld")
}

/// The desktop file's name, else what the bus name says without the part that tells two instances apart.
fn app_id(name: &str, desktop: Option<&str>) -> String {
    let own = name.strip_prefix(PREFIX).unwrap_or(name);
    let own = own.split_once(".instance").map_or(own, |(app, _)| app);
    desktop.filter(|d| !d.is_empty()).unwrap_or(own).to_string()
}

/// What a signal means here.
fn news(member: &str, args: &[Value]) -> Option<Cmd> {
    match member {
        "NameOwnerChanged" => args.first()?.text().filter(|n| is_player(n)).map(|_| Cmd::Sessions),
        "PropertiesChanged" | "Seeked" => Some(Cmd::Players),
        _ => None,
    }
}

/// All the news of a moment, up to the first thing the user wants, which does not wait. `true`: players came or went.
fn gather(first: Cmd, rx: &Receiver<Cmd>) -> (bool, Option<Cmd>) {
    let (mut sessions, mut next, until) = (false, first, Instant::now() + SETTLE);
    loop {
        match next {
            Cmd::Sessions => sessions = true,
            Cmd::Players | Cmd::Song | Cmd::Changed => {}
            wish => return (sessions, Some(wish)),
        }
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(c) => next = c,
            Err(_) => return (sessions, None),
        }
    }
}

static QUIET: Mutex<Vec<String>> = Mutex::new(vec![]);
/// These players only come up when no other one plays. `Cmd::Sessions` makes it count at once.
pub fn quiet(players: &[String]) {
    *QUIET.lock().unwrap() = players.to_vec();
}
/// Whose music to follow. If `current` is a quiet one, whoever plays comes first, or the one `before`.
fn follow<'a>(current: &'a str, before: &'a str, players: &'a [Player], quiet: &[String]) -> &'a str {
    let loud = |p: &&Player| !quiet.contains(&p.app);
    if !quiet.iter().any(|q| q == current) {
        return current;
    }
    let plays = players.iter().filter(loud).find(|p| p.playing);
    plays.or_else(|| players.iter().filter(loud).find(|p| p.app == before)).map_or(current, |p| &p.app)
}

/// MPRIS names no current player. Of `(playing, when it last began)`, one that plays wins, then the latest, then the first.
fn current(ranks: &[(bool, u64)]) -> Option<usize> {
    (0..ranks.len()).rev().max_by_key(|&i| ranks[i])
}

/// The method a preview button stands for, if the player takes it now.
fn method(button: Button, s: &Status) -> Option<&'static str> {
    match button {
        Button::Previous if s.can_prev => Some("Previous"),
        Button::Next if s.can_next => Some("Next"),
        Button::Pause if s.playing && s.can_pause => Some("Pause"),
        Button::Play if !s.playing && s.can_play => Some("Play"),
        _ => None,
    }
}

/// `SetPosition` needs the track's id, and some give none that will do. Then it is `Seek`, by the difference.
fn seek(id: &str, from: i64, to: i64) -> (&'static str, Vec<Arg<'_>>) {
    if is_path(id) && id != NO_TRACK {
        ("SetPosition", vec![Arg::Path(id), Arg::I64(to)])
    } else {
        ("Seek", vec![Arg::I64(to - from)])
    }
}

struct Transport {
    key: u64,
    name: String,
    /// Its very connection, so that nothing meant for a player reaches one that took its name.
    owner: String,
    app: String,
    playing: bool,
    /// When it last began to play, counted in beginnings.
    started: u64,
    /// Its latest answer and when that came.
    last: Option<(Status, Instant)>,
}
impl Transport {
    fn look(&mut self, bus: &Connection, beginnings: &mut u64) {
        self.last = properties(bus, &self.owner, PLAYER).map(|all| (status(&all), Instant::now()));
        let Some((s, _)) = &self.last else { return };
        if s.playing && !self.playing {
            *beginnings += 1;
            self.started = *beginnings;
        }
        self.playing = s.playing;
    }
    fn player(&self) -> Option<Player> {
        let (s, _) = self.last.as_ref()?;
        let can_play_pause = if s.playing { s.can_pause } else { s.can_play };
        Some(Player { key: self.key, app: self.app.clone(), playing: s.playing, can_play_pause, can_prev: s.can_prev, can_next: s.can_next })
    }
    fn tell(&self, bus: &Connection, method: &str, args: &[Arg]) {
        bus.tell(&self.owner, PATH, PLAYER, method, args);
    }
}

fn properties(bus: &Connection, owner: &str, interface: &str) -> Option<Value> {
    bus.call(owner, PATH, PROPERTIES, "GetAll", &[Arg::Str(interface)])?.into_iter().next()
}

fn owner(bus: &Connection, name: &str) -> Option<String> {
    bus.call(DAEMON, DAEMON_PATH, DAEMON, "GetNameOwner", &[Arg::Str(name)])?.first()?.text().map(str::to_string)
}

/// Who is on the bus now. Those that stayed keep their key and their place.
fn sessions(bus: &Connection, mut all: Vec<Transport>, sequence: &mut u64) -> Vec<Transport> {
    let Some(reply) = bus.call(DAEMON, DAEMON_PATH, DAEMON, "ListNames", &[]) else { return all };
    let names = reply.first().map(Value::items).unwrap_or_default();
    let mut found: Vec<(String, String)> = names.iter().filter_map(Value::text).filter(|n| is_player(n)).filter_map(|n| owner(bus, n).map(|o| (n.to_string(), o))).collect();
    found.sort();
    all.retain(|t| found.iter().any(|(name, owner)| *name == t.name && *owner == t.owner));
    for (name, owner) in found {
        if all.iter().any(|t| t.name == name) {
            continue;
        }
        *sequence += 1;
        let root = properties(bus, &owner, ROOT);
        let app = app_id(&name, root.as_ref().and_then(|r| r.get("DesktopEntry")).and_then(Value::text));
        all.push(Transport { key: *sequence, name, owner, app, playing: false, started: 0, last: None });
    }
    all
}

/// Those that offer something to play.
fn offered(all: &[Transport]) -> Vec<(&Transport, &Status, Instant)> {
    all.iter().filter_map(|t| t.last.as_ref().map(|(s, at)| (t, s, *at))).filter(|(_, s, _)| !s.title.is_empty()).collect()
}

/// The one to show, with its key: what the user picked, else the current one.
fn choose(all: &[Transport], players: &[Player], picked: Option<u64>, before: &str, quiet: &[String]) -> Option<(u64, Track)> {
    let offered = offered(all);
    let chosen = picked.and_then(|key| offered.iter().position(|(t, ..)| t.key == key)).or_else(|| {
        let ranks: Vec<_> = offered.iter().map(|(t, s, _)| (s.playing, t.started)).collect();
        let now = current(&ranks)?;
        let app = follow(&offered[now].0.app, before, players, quiet);
        if app == offered[now].0.app {
            return Some(now);
        }
        let playing = offered.iter().position(|(t, s, _)| t.app == app && s.playing);
        playing.or_else(|| offered.iter().position(|(t, ..)| t.app == app)).or(Some(now))
    })?;
    let (t, s, at) = offered[chosen];
    let seconds = |us: i64| us as f64 / 1e6;
    let track = Track {
        app: t.app.clone(),
        title: s.title.clone(),
        artist: s.artist.clone(),
        cover: None,
        playing: s.playing,
        position: seconds(s.position),
        duration: seconds(s.length),
        at,
        can_next: s.can_next,
        can_prev: s.can_prev,
        can_seek: s.can_seek && s.length > 0,
        source: Some(chosen),
        sources: offered.len(),
    };
    Some((t.key, track))
}

/// Does what the user wants: a preview button for its player, the rest for the one shown.
fn act(bus: &Connection, wish: Cmd, all: &[Transport], shown: Option<u64>) {
    let find = |key: u64| all.iter().find(|t| t.key == key);
    if let Cmd::Preview(key, button) = wish {
        let found = find(key).and_then(|t| method(button, &t.last.as_ref()?.0).map(|m| (t, m)));
        if let Some((t, method)) = found {
            t.tell(bus, method, &[]);
        }
        return;
    }
    let Some(t) = shown.and_then(find) else { return };
    match wish {
        Cmd::Toggle => t.tell(bus, "PlayPause", &[]),
        Cmd::Next => t.tell(bus, "Next", &[]),
        Cmd::Prev => t.tell(bus, "Previous", &[]),
        Cmd::Seek(to) => {
            if let Some((s, at)) = &t.last {
                let since = if s.playing { at.elapsed().as_micros() as i64 } else { 0 };
                let (method, args) = seek(&s.id, s.position + since, (to.max(0.0) * 1e6) as i64);
                t.tell(bus, method, &args);
            }
        }
        _ => {}
    }
}

pub fn start(post: Post<Option<Track>>, post_players: Post<Vec<Player>>) -> Sender<Cmd> {
    let (tx, rx) = channel();
    let own = tx.clone();
    crate::util::thread("media", move || {
        let (Some(signals), Some(bus)) = (Connection::open(Bus::Session), Connection::open(Bus::Session)) else { return };
        // Listening starts before the first look, so that nothing falls between the two.
        if !MATCHES.iter().all(|rule| signals.listen(rule)) {
            return;
        }
        crate::util::thread("media signals", move || {
            while let Some(signal) = signals.signal() {
                if let Some(c) = news(&signal.member, &signal.args) {
                    let _ = own.send(c);
                }
            }
        });
        let mut all: Vec<Transport> = vec![];
        let mut players: Vec<Player> = vec![];
        let (mut sequence, mut beginnings) = (0, 0);
        let (mut picked, mut shown, mut before) = (None, None, String::new());
        let mut last: Option<Track> = None;
        let (mut changed, mut wish) = (true, None);
        loop {
            match wish {
                Some(Cmd::Source(i)) => picked = offered(&all).get(i).map(|(t, ..)| t.key).or(picked),
                Some(wish) => act(&bus, wish, &all, shown),
                None => {}
            }
            if changed {
                all = sessions(&bus, all, &mut sequence);
            }
            all.iter_mut().for_each(|t| t.look(&bus, &mut beginnings));
            let next: Vec<Player> = all.iter().filter_map(Transport::player).collect();
            if players != next {
                players = next;
                post_players(players.clone());
            }
            let quiet = QUIET.lock().unwrap().clone();
            let chosen = choose(&all, &players, picked, &before, &quiet);
            shown = chosen.as_ref().map(|c| c.0);
            let now = chosen.map(|c| c.1);
            if let Some(t) = &now {
                before.clone_from(&t.app);
            }
            if now != last {
                last = now.clone();
                post(now);
            }
            (changed, wish) = match rx.recv() {
                Ok(c) => gather(c, &rx),
                Err(_) => break,
            };
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Value {
        Value::Str(s.into())
    }
    fn dict<const N: usize>(entries: [(&str, Value); N]) -> Value {
        Value::Dict(entries.into_iter().map(|(k, v)| (text(k), v)).collect())
    }
    fn player(app: &str, playing: bool) -> Player {
        Player { key: 0, app: app.into(), playing, can_play_pause: true, can_prev: true, can_next: true }
    }
    fn transport(key: u64, title: &str, playing: bool, started: u64) -> Transport {
        let status = Status { title: title.into(), playing, ..Default::default() };
        Transport { key, name: String::new(), owner: String::new(), app: format!("app{key}"), playing, started, last: Some((status, Instant::now())) }
    }

    #[test]
    fn reads_what_a_player_says() {
        let metadata = dict([("xesam:title", text("T")), ("xesam:artist", Value::Array(vec![text("A"), text("B")])), ("mpris:length", Value::UInt(2_000_000))]);
        let all = dict([("PlaybackStatus", text("Playing")), ("Position", Value::Int(-5)), ("CanGoNext", Value::Bool(true)), ("Metadata", metadata)]);
        let s = status(&all);
        assert_eq!((s.playing, s.title.as_str(), s.artist.as_str(), s.position, s.length), (true, "T", "A, B", 0, 2_000_000));
        assert_eq!((s.can_next, s.can_prev, s.id.as_str()), (true, false, ""));
        let endless = dict([("mpris:length", Value::Int(i64::MAX)), ("xesam:artist", text("A"))]);
        let s = status(&dict([("Metadata", endless), ("CanControl", Value::Bool(false)), ("CanPlay", Value::Bool(true))]));
        assert_eq!((s.length, s.artist.as_str(), s.can_play), (0, "A", false));
    }

    #[test]
    fn names_tell_the_app() {
        assert_eq!(app_id("org.mpris.MediaPlayer2.firefox.instance_1_84", None), "firefox");
        assert_eq!(app_id("org.mpris.MediaPlayer2.chromium.instance123", Some("")), "chromium");
        assert_eq!(app_id("org.mpris.MediaPlayer2.x", Some("com.example.Player")), "com.example.Player");
        assert!(is_player("org.mpris.MediaPlayer2.vlc"));
        assert!(!is_player("org.mpris.MediaPlayer2.playerctld") && !is_player("org.example.vlc"));
    }

    #[test]
    fn signals_become_news() {
        assert_eq!(news("NameOwnerChanged", &[text("org.mpris.MediaPlayer2.vlc")]), Some(Cmd::Sessions));
        assert_eq!(news("NameOwnerChanged", &[text("org.example")]), None);
        assert_eq!(news("Seeked", &[]), Some(Cmd::Players));
        assert_eq!(news("NameAcquired", &[]), None);
    }

    #[test]
    fn the_latest_to_play_is_current() {
        assert_eq!(current(&[]), None);
        assert_eq!(current(&[(false, 0), (false, 0)]), Some(0));
        assert_eq!(current(&[(true, 1), (true, 2), (false, 3)]), Some(1));
        assert_eq!(current(&[(false, 1), (false, 2)]), Some(1));
    }

    #[test]
    fn a_picked_player_stays_and_one_without_a_title_is_left_out() {
        let all = [transport(1, "", true, 3), transport(2, "two", false, 1), transport(3, "three", true, 2)];
        let shown = |picked| choose(&all, &[], picked, "", &[]).map(|(key, t)| (key, t.source, t.sources));
        assert_eq!(shown(None), Some((3, Some(1), 2)));
        assert_eq!(shown(Some(2)), Some((2, Some(0), 2)));
        assert_eq!(shown(Some(9)), Some((3, Some(1), 2)));
    }

    #[test]
    fn a_quiet_player_leaves_the_place_to_another() {
        let quiet = ["video".to_string()];
        let both = [player("video", true), player("songs", true)];
        assert_eq!(follow("video", "", &both, &[]), "video");
        assert_eq!(follow("video", "", &both, &quiet), "songs");
        let paused = [player("video", true), player("songs", false)];
        assert_eq!(follow("video", "songs", &paused, &quiet), "songs");
        assert_eq!(follow("video", "", &paused, &quiet), "video");
    }

    #[test]
    fn buttons_and_seeking_become_methods() {
        let s = Status { playing: true, can_pause: true, can_play: true, can_next: true, ..Default::default() };
        assert_eq!(method(Button::Pause, &s), Some("Pause"));
        assert_eq!(method(Button::Play, &s), None);
        assert_eq!(method(Button::Next, &s), Some("Next"));
        assert_eq!(method(Button::Previous, &s), None);
        assert_eq!(seek("/t/1", 5, 9), ("SetPosition", vec![Arg::Path("/t/1"), Arg::I64(9)]));
        assert_eq!(seek("spotify:track:1", 5, 9), ("Seek", vec![Arg::I64(4)]));
        assert_eq!(seek(NO_TRACK, 9, 5), ("Seek", vec![Arg::I64(-4)]));
    }

    #[test]
    fn news_come_together_and_wishes_at_once() {
        let (tx, rx) = channel();
        [Cmd::Players, Cmd::Sessions].iter().for_each(|c| tx.send(*c).unwrap());
        assert_eq!(gather(Cmd::Changed, &rx), (true, None));
        [Cmd::Toggle, Cmd::Changed].iter().for_each(|c| tx.send(*c).unwrap());
        assert_eq!(gather(Cmd::Players, &rx), (false, Some(Cmd::Toggle)));
        assert_eq!(rx.try_recv(), Ok(Cmd::Changed), "what came later is still there");
    }

    fn until(rx: &Receiver<Option<Track>>, what: impl Fn(&Track) -> bool) -> Track {
        loop {
            let track = rx.recv_timeout(Duration::from_secs(5)).expect("no such news from the player");
            if let Some(track) = track {
                if what(&track) {
                    return track;
                }
            }
        }
    }

    /// `tests/fake_player.py` says how to run this.
    #[test]
    #[ignore = "needs a session bus with the fake player"]
    fn follows_a_player_on_the_bus() {
        let (tx, rx) = channel::<Option<Track>>();
        let post = move |t: Option<Track>| {
            let _ = tx.send(t);
        };
        let cmds = start(Arc::new(post), Arc::new(|_: Vec<Player>| {}));
        let t = until(&rx, |t| t.playing);
        assert_eq!((t.app.as_str(), t.title.as_str(), t.artist.as_str(), t.duration), ("fake-player", "Song 1", "A, B", 200.0));
        cmds.send(Cmd::Toggle).unwrap();
        until(&rx, |t| !t.playing);
        cmds.send(Cmd::Seek(30.0)).unwrap();
        until(&rx, |t| (t.position - 30.0).abs() < 1.0);
        cmds.send(Cmd::Next).unwrap();
        until(&rx, |t| t.title == "Song 2");
    }
}
