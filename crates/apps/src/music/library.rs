//! Music's library: every track under `Music/` on the user store, with its tags, kept in an
//! SQLite database in the app's own folder, so that opening the app needn't read every file
//! again. A scan walks the folder and reads the tags only of files that are new or changed
//! since the last, by size and time; the tracks are then read back whole, as the pages work
//! from all of them. The database's tracks can always be made again from the store; its
//! playlists are only there, and name their tracks by where they are under `Music/`.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::{Connection, params};
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{Limit, MetadataOptions, MetadataRevision, StandardTagKey};
use symphonia::core::probe::Hint;

/// The folder on the store the tracks are in.
pub const FOLDER: &str = "Music";
pub const EXTENSIONS: &[&str] = &["mp3", "flac", "ogg", "oga", "m4a", "aac", "wav"];
/// How deep into `Music/` tracks are looked for: an artist's folder, an album's, a disc's.
const DEPTH: usize = 6;
/// The database, in the app's folder.
const DATABASE: &str = "library.sqlite";
/// Which layout the database has: 1 had the tracks, and 2 the playlists too.
const SCHEMA: i32 = 2;
/// Tracks written to the database at a time, so that a scan cut short keeps most of its work.
const BATCH: usize = 50;

/// A track and its tags, where the tags are missing filled in from its file's name and folders.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// Where it is under `Music/`.
    pub path: String,
    pub title: String,
    pub artist: String,
    /// Whose album it's on: the album artist, or the artist.
    pub album_artist: String,
    pub album: String,
    pub disc: u32,
    pub number: u32,
    pub year: u32,
    /// How long it is, or 0 if its file doesn't say.
    pub seconds: u32,
}

impl Track {
    /// Where its file is, on the store at `store`.
    pub fn file(&self, store: &Path) -> PathBuf {
        store.join(FOLDER).join(&self.path)
    }
}

/// What a scan did.
#[derive(Debug, Default, PartialEq)]
pub struct Scanned {
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
}

pub fn open(dir: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(dir.join(DATABASE))?;
    let version: i32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > SCHEMA {
        // From a later build: the tracks can be made again, and the playlists stay.
        db.execute_batch("DROP TABLE IF EXISTS tracks; PRAGMA user_version = 0;")?;
        return open_again(db, dir);
    }
    if version < 1 {
        db.execute_batch(
            "CREATE TABLE tracks (
                 path TEXT PRIMARY KEY,
                 size INTEGER NOT NULL,
                 modified INTEGER NOT NULL,
                 title TEXT NOT NULL,
                 artist TEXT NOT NULL,
                 album_artist TEXT NOT NULL,
                 album TEXT NOT NULL,
                 disc INTEGER NOT NULL,
                 number INTEGER NOT NULL,
                 year INTEGER NOT NULL,
                 seconds INTEGER NOT NULL
             );
             PRAGMA user_version = 1;",
        )?;
    }
    if version < 2 {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS playlists (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS entries (
                 playlist INTEGER NOT NULL,
                 position INTEGER NOT NULL,
                 path TEXT NOT NULL,
                 PRIMARY KEY (playlist, position)
             );
             PRAGMA user_version = 2;",
        )?;
    }
    Ok(db)
}

fn open_again(db: Connection, dir: &Path) -> rusqlite::Result<Connection> {
    drop(db);
    open(dir)
}

/// A playlist, with its tracks in order, by where they are under `Music/`, and each one's
/// place in the list, which stays its own as others are taken out.
#[derive(Clone, Debug, PartialEq)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    pub entries: Vec<(i64, String)>,
}

/// The playlists, by name.
pub fn playlists(db: &Connection) -> rusqlite::Result<Vec<Playlist>> {
    let mut lists: Vec<Playlist> = db.prepare("SELECT id, name FROM playlists ORDER BY name COLLATE NOCASE, id")?.query_map([], |r| Ok(Playlist { id: r.get(0)?, name: r.get(1)?, entries: Vec::new() }))?.collect::<rusqlite::Result<_>>()?;
    let mut query = db.prepare("SELECT position, path FROM entries WHERE playlist = ?1 ORDER BY position")?;
    for list in &mut lists {
        list.entries = query.query_map([list.id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    }
    Ok(lists)
}

/// A new playlist called `name`, with `paths` in it.
pub fn create(db: &mut Connection, name: &str, paths: &[String]) -> rusqlite::Result<i64> {
    let tx = db.transaction()?;
    tx.execute("INSERT INTO playlists (name) VALUES (?1)", [name])?;
    let id = tx.last_insert_rowid();
    for (i, path) in paths.iter().enumerate() {
        tx.execute("INSERT INTO entries (playlist, position, path) VALUES (?1, ?2, ?3)", params![id, i as i64, path])?;
    }
    tx.commit()?;
    Ok(id)
}

pub fn rename(db: &Connection, id: i64, name: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE playlists SET name = ?1 WHERE id = ?2", params![name, id]).map(drop)
}

pub fn delete(db: &mut Connection, id: i64) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    tx.execute("DELETE FROM entries WHERE playlist = ?1", [id])?;
    tx.execute("DELETE FROM playlists WHERE id = ?1", [id])?;
    tx.commit()
}

/// Puts `path` at the end of the playlist.
pub fn add(db: &Connection, id: i64, path: &str) -> rusqlite::Result<()> {
    db.execute("INSERT INTO entries (playlist, position, path) SELECT ?1, COALESCE(MAX(position), -1) + 1, ?2 FROM entries WHERE playlist = ?1", params![id, path]).map(drop)
}

/// Takes the track at `position` out of the playlist.
pub fn remove(db: &Connection, id: i64, position: i64) -> rusqlite::Result<()> {
    db.execute("DELETE FROM entries WHERE playlist = ?1 AND position = ?2", params![id, position]).map(drop)
}

/// Every track, as the database has them.
pub fn tracks(db: &Connection) -> rusqlite::Result<Vec<Track>> {
    let mut query = db.prepare("SELECT path, title, artist, album_artist, album, disc, number, year, seconds FROM tracks")?;
    let rows = query.query_map([], |r| {
        Ok(Track {
            path: r.get(0)?,
            title: r.get(1)?,
            artist: r.get(2)?,
            album_artist: r.get(3)?,
            album: r.get(4)?,
            disc: r.get(5)?,
            number: r.get(6)?,
            year: r.get(7)?,
            seconds: r.get(8)?,
        })
    })?;
    rows.collect()
}

/// Brings the database up to date with the tracks under `root`, which is `Music/`.
pub fn scan(db: &mut Connection, root: &Path) -> rusqlite::Result<Scanned> {
    let mut found = Vec::new();
    walk(root, root, DEPTH, &mut found);
    let known: HashMap<String, (i64, i64)> = {
        let mut query = db.prepare("SELECT path, size, modified FROM tracks")?;
        query.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?.collect::<rusqlite::Result<_>>()?
    };
    let mut scanned = Scanned::default();
    let mut seen = std::collections::HashSet::new();
    let changed: Vec<&Found> = found
        .iter()
        .filter(|f| {
            seen.insert(f.path.clone());
            match known.get(&f.path) {
                None => {
                    scanned.added += 1;
                    true
                }
                Some(&(size, modified)) if (size, modified) != (f.size, f.modified) => {
                    scanned.changed += 1;
                    true
                }
                Some(_) => false,
            }
        })
        .collect();
    for batch in changed.chunks(BATCH) {
        let tx = db.transaction()?;
        for f in batch {
            let t = read(root, f);
            tx.execute(
                "INSERT OR REPLACE INTO tracks (path, size, modified, title, artist, album_artist, album, disc, number, year, seconds)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![t.path, f.size, f.modified, t.title, t.artist, t.album_artist, t.album, t.disc, t.number, t.year, t.seconds],
            )?;
        }
        tx.commit()?;
    }
    let gone: Vec<&String> = known.keys().filter(|p| !seen.contains(*p)).collect();
    if !gone.is_empty() {
        let tx = db.transaction()?;
        for path in &gone {
            tx.execute("DELETE FROM tracks WHERE path = ?1", [path])?;
        }
        tx.commit()?;
        scanned.removed = gone.len();
    }
    Ok(scanned)
}

/// A file found under `Music/`.
struct Found {
    path: String,
    size: i64,
    modified: i64,
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<Found>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            if depth > 1 {
                walk(root, &path, depth - 1, out);
            }
            continue;
        }
        let extension = path.extension().and_then(|e| e.to_str()).map(str::to_lowercase).unwrap_or_default();
        if !EXTENSIONS.contains(&extension.as_str()) {
            continue;
        }
        let Ok(relative) = path.strip_prefix(root) else { continue };
        let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
        out.push(Found { path: relative.to_string_lossy().into_owned(), size: meta.len() as i64, modified });
    }
}

/// A track's tags, from its file, with what's missing filled in from where it is: the title
/// from the file's name, the album from its folder and the artist from the one above.
fn read(root: &Path, found: &Found) -> Track {
    let path = Path::new(&found.path);
    let folders: Vec<String> = path.parent().map(|p| p.iter().map(|c| c.to_string_lossy().into_owned()).collect()).unwrap_or_default();
    let mut track = Track {
        path: found.path.clone(),
        title: path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
        artist: String::new(),
        album_artist: String::new(),
        album: String::new(),
        disc: 0,
        number: 0,
        year: 0,
        seconds: 0,
    };
    if let Err(e) = tags(&root.join(path), &mut track) {
        eprintln!("tags of {}: {e}", found.path);
    }
    if track.album.is_empty() {
        track.album = folders.last().cloned().unwrap_or_else(|| "Unknown album".to_owned());
    }
    if track.artist.is_empty() {
        track.artist = if folders.len() >= 2 { folders[folders.len() - 2].clone() } else { "Unknown artist".to_owned() };
    }
    if track.album_artist.is_empty() {
        track.album_artist = track.artist.clone();
    }
    track
}

/// Fills `track` in from the tags in its file, and its length from the container.
fn tags(file: &Path, track: &mut Track) -> Result<(), String> {
    let source = MediaSourceStream::new(Box::new(File::open(file).map_err(|e| e.to_string())?), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = file.extension().and_then(|e| e.to_str()) {
        hint.with_extension(extension);
    }
    // The pictures aren't wanted here, only the words.
    let options = MetadataOptions { limit_visual_bytes: Limit::Maximum(0), ..Default::default() };
    let mut probed = symphonia::default::get_probe().format(&hint, source, &FormatOptions::default(), &options).map_err(|e| e.to_string())?;
    if let Some(revision) = probed.metadata.get().as_ref().and_then(|m| m.current()) {
        apply(revision, track);
    }
    if let Some(revision) = probed.format.metadata().current() {
        apply(revision, track);
    }
    if let Some(params) = probed.format.default_track().map(|t| &t.codec_params)
        && let (Some(frames), Some(rate)) = (params.n_frames, params.sample_rate)
        && rate > 0
    {
        track.seconds = (frames / u64::from(rate)) as u32;
    }
    Ok(())
}

fn apply(revision: &MetadataRevision, track: &mut Track) {
    for tag in revision.tags() {
        let value = tag.value.to_string();
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match tag.std_key {
            Some(StandardTagKey::TrackTitle) => track.title = value.to_owned(),
            Some(StandardTagKey::Artist) => track.artist = value.to_owned(),
            Some(StandardTagKey::AlbumArtist) => track.album_artist = value.to_owned(),
            Some(StandardTagKey::Album) => track.album = value.to_owned(),
            Some(StandardTagKey::TrackNumber) => track.number = leading_number(value),
            Some(StandardTagKey::DiscNumber) => track.disc = leading_number(value),
            Some(StandardTagKey::Date | StandardTagKey::ReleaseDate | StandardTagKey::OriginalDate) if track.year == 0 => track.year = leading_number(value),
            _ => {}
        }
    }
}

/// The number a tag starts with: 3 of "3/12", 2019 of "2019-04-01".
fn leading_number(value: &str) -> u32 {
    value.chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0)
}

/// The library as the pages show it: artists, their albums, and the songs on those, each in
/// order, as places in the list of tracks.
#[derive(Debug, Default, PartialEq)]
pub struct Index {
    pub tracks: Vec<Track>,
    pub artists: Vec<Artist>,
    pub albums: Vec<Album>,
    /// Every track, by title.
    pub songs: Vec<usize>,
    /// Where each track is in [`Index::tracks`], by where it is under `Music/`.
    pub by_path: HashMap<String, usize>,
}

#[derive(Debug, PartialEq)]
pub struct Artist {
    pub name: String,
    /// Places in [`Index::albums`].
    pub albums: Vec<usize>,
    pub songs: usize,
}

#[derive(Debug, PartialEq)]
pub struct Album {
    pub title: String,
    pub artist: String,
    pub year: u32,
    /// Places in [`Index::tracks`], by disc and number.
    pub tracks: Vec<usize>,
}

impl Album {
    pub fn seconds(&self, index: &Index) -> u32 {
        self.tracks.iter().map(|&t| index.tracks[t].seconds).sum()
    }
}

/// How names sort: without case, and without a leading "The ".
fn sort_key(name: &str) -> String {
    let lower = name.to_lowercase();
    lower.strip_prefix("the ").map(str::to_owned).unwrap_or(lower)
}

impl Index {
    pub fn new(tracks: Vec<Track>) -> Index {
        let mut by_album: HashMap<(String, String), Vec<usize>> = HashMap::new();
        for (i, t) in tracks.iter().enumerate() {
            by_album.entry((t.album_artist.clone(), t.album.clone())).or_default().push(i);
        }
        let mut albums: Vec<Album> = by_album
            .into_iter()
            .map(|((artist, title), mut list)| {
                list.sort_by_key(|&i| (tracks[i].disc, tracks[i].number, sort_key(&tracks[i].title)));
                let year = list.iter().map(|&i| tracks[i].year).max().unwrap_or(0);
                Album { title, artist, year, tracks: list }
            })
            .collect();
        albums.sort_by_key(|a| (sort_key(&a.artist), a.year, sort_key(&a.title)));
        let mut artists: Vec<Artist> = Vec::new();
        for (i, album) in albums.iter().enumerate() {
            match artists.last_mut() {
                Some(a) if a.name == album.artist => {
                    a.albums.push(i);
                    a.songs += album.tracks.len();
                }
                _ => artists.push(Artist { name: album.artist.clone(), albums: vec![i], songs: album.tracks.len() }),
            }
        }
        let mut songs: Vec<usize> = (0..tracks.len()).collect();
        songs.sort_by_key(|&i| (sort_key(&tracks[i].title), sort_key(&tracks[i].artist)));
        let by_path = tracks.iter().enumerate().map(|(i, t)| (t.path.clone(), i)).collect();
        Index { tracks, artists, albums, songs, by_path }
    }

    /// Every track on the artist's albums, in order.
    pub fn artist_tracks(&self, artist: &Artist) -> Vec<usize> {
        artist.albums.iter().flat_map(|&a| self.albums[a].tracks.iter().copied()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(path: &str, title: &str, artist: &str, album: &str, number: u32, year: u32) -> Track {
        Track { path: path.into(), title: title.into(), artist: artist.into(), album_artist: artist.into(), album: album.into(), disc: 1, number, year, seconds: 200 }
    }

    #[test]
    fn the_index_groups_albums_under_artists_in_order() {
        let index = Index::new(vec![
            track("b/2.mp3", "Second", "The Band", "Later", 2, 2020),
            track("a/1.mp3", "One", "Ana", "Only", 1, 2019),
            track("b/1.mp3", "First", "The Band", "Later", 1, 2020),
            track("b/x.mp3", "Early", "The Band", "Earlier", 1, 2010),
        ]);
        let names: Vec<&str> = index.artists.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Ana", "The Band"], "\"The\" is passed over in sorting");
        let band = &index.artists[1];
        let albums: Vec<&str> = band.albums.iter().map(|&a| index.albums[a].title.as_str()).collect();
        assert_eq!(albums, ["Earlier", "Later"], "by year");
        let later: Vec<&str> = index.albums[band.albums[1]].tracks.iter().map(|&t| index.tracks[t].title.as_str()).collect();
        assert_eq!(later, ["First", "Second"], "by number");
        assert_eq!(band.songs, 3);
        let songs: Vec<&str> = index.songs.iter().map(|&t| index.tracks[t].title.as_str()).collect();
        assert_eq!(songs, ["Early", "First", "One", "Second"]);
    }

    #[test]
    fn playlists_keep_their_order_and_outlast_the_tracks() {
        let dir = std::env::temp_dir().join(format!("dwindle-music-lists-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = open(&dir).unwrap();
        let walks = create(&mut db, "Walks", &["a.mp3".into()]).unwrap();
        add(&db, walks, "b.mp3").unwrap();
        add(&db, walks, "c.mp3").unwrap();
        remove(&db, walks, 1).unwrap();
        add(&db, walks, "d.mp3").unwrap();
        create(&mut db, "Morning", &[]).unwrap();
        let lists = playlists(&db).unwrap();
        assert_eq!(lists.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["Morning", "Walks"]);
        let paths: Vec<&str> = lists[1].entries.iter().map(|(_, p)| p.as_str()).collect();
        assert_eq!(paths, ["a.mp3", "c.mp3", "d.mp3"]);
        rename(&db, walks, "Long walks").unwrap();
        // A database from a later build has its tracks made again, and keeps its playlists.
        drop(db);
        let db = Connection::open(dir.join(DATABASE)).unwrap();
        db.execute_batch("PRAGMA user_version = 3;").unwrap();
        drop(db);
        let mut db = open(&dir).unwrap();
        assert_eq!(playlists(&db).unwrap()[0].name, "Long walks");
        assert!(tracks(&db).unwrap().is_empty(), "the tracks are there to scan into again");
        delete(&mut db, walks).unwrap();
        assert_eq!(playlists(&db).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_database_from_before_playlists_keeps_its_tracks() {
        let dir = std::env::temp_dir().join(format!("dwindle-music-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        {
            let db = Connection::open(dir.join(DATABASE)).unwrap();
            db.execute_batch(
                "CREATE TABLE tracks (path TEXT PRIMARY KEY, size INTEGER NOT NULL, modified INTEGER NOT NULL, title TEXT NOT NULL, artist TEXT NOT NULL,
                 album_artist TEXT NOT NULL, album TEXT NOT NULL, disc INTEGER NOT NULL, number INTEGER NOT NULL, year INTEGER NOT NULL, seconds INTEGER NOT NULL);
                 INSERT INTO tracks VALUES ('x.mp3', 1, 1, 'X', 'A', 'A', 'B', 1, 1, 2000, 60);
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let db = open(&dir).unwrap();
        assert_eq!(tracks(&db).unwrap().len(), 1);
        assert!(playlists(&db).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn numbers_are_read_from_the_start_of_a_tag() {
        assert_eq!(leading_number("3/12"), 3);
        assert_eq!(leading_number("2019-04-01"), 2019);
        assert_eq!(leading_number("side A"), 0);
    }

    #[test]
    fn a_scan_adds_changes_and_removes_and_fills_in_from_folders() {
        let dir = std::env::temp_dir().join(format!("dwindle-music-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join(FOLDER);
        std::fs::create_dir_all(root.join("Artist/Album")).unwrap();
        // Not music as far as the tags go: what's missing comes from the folders.
        std::fs::write(root.join("Artist/Album/01 Song.mp3"), b"not really").unwrap();
        std::fs::write(root.join("Artist/Album/cover.jpg"), b"").unwrap();
        let mut db = open(&dir).unwrap();
        assert_eq!(scan(&mut db, &root).unwrap(), Scanned { added: 1, changed: 0, removed: 0 });
        let tracks = tracks(&db).unwrap();
        assert_eq!((tracks[0].title.as_str(), tracks[0].album.as_str(), tracks[0].artist.as_str()), ("01 Song", "Album", "Artist"));
        assert_eq!(scan(&mut db, &root).unwrap(), Scanned::default(), "nothing new");
        std::fs::remove_file(root.join("Artist/Album/01 Song.mp3")).unwrap();
        assert_eq!(scan(&mut db, &root).unwrap(), Scanned { added: 0, changed: 0, removed: 1 });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
