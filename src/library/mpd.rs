//! The MPD / rmpd text protocol, just enough for `update`. Blocking; each step (connect, read,
//! write) times out after [`TIMEOUT`].

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Component, Path};
use std::time::Duration;

/// How long a server has for each step.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// Sends `update` to an MPD or rmpd server (TCP `host:port`, or the path of a Unix socket):
/// reads the `OK MPD` greeting, sends `password` when set, then `update "<dir>"` with `dir`
/// quoted and escaped, or a bare `update` for `None`, and expects `updating_db` then `OK`. An
/// `ACK` line is the error.
///
/// # Errors
/// A message for a connection failure, a timeout, a server that is not MPD, a `dir` or password
/// with a line break, or the server's `ACK`.
pub fn update(address: &str, password: Option<&str>, dir: Option<&str>) -> Result<(), String> {
    if address.starts_with('/') {
        #[cfg(unix)]
        {
            let stream = std::os::unix::net::UnixStream::connect(address).map_err(err)?;
            stream.set_read_timeout(Some(TIMEOUT)).map_err(err)?;
            stream.set_write_timeout(Some(TIMEOUT)).map_err(err)?;
            converse(stream, password, dir)
        }
        #[cfg(not(unix))]
        {
            Err("Unix sockets are not supported on this system".to_owned())
        }
    } else {
        let mut last = "no address".to_owned();
        for socket in address.to_socket_addrs().map_err(err)? {
            match TcpStream::connect_timeout(&socket, TIMEOUT) {
                Ok(stream) => {
                    stream.set_read_timeout(Some(TIMEOUT)).map_err(err)?;
                    stream.set_write_timeout(Some(TIMEOUT)).map_err(err)?;
                    return converse(stream, password, dir);
                }
                Err(error) => last = timeout_text(&error),
            }
        }
        Err(last)
    }
}

/// The path `update` names for `imported`: relative to `music_dir` (or `library_dir` when that is
/// `None`), `/` separated; `None` when `imported` is not under it or is it (the whole database
/// is updated).
#[must_use]
pub fn path(music_dir: Option<&Path>, library_dir: &Path, imported: &Path) -> Option<String> {
    let base = music_dir.unwrap_or(library_dir);
    let relative = imported.strip_prefix(base).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy()),
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn err(error: std::io::Error) -> String {
    timeout_text(&error)
}

fn timeout_text(error: &std::io::Error) -> String {
    if matches!(
        error.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    ) {
        "timed out".to_owned()
    } else {
        error.to_string()
    }
}

/// A quoted MPD argument: `"` and `\` escaped. A line break would end the command, so it is
/// refused.
fn quote(argument: &str) -> Result<String, String> {
    if argument.contains(['\n', '\r']) {
        return Err("a line break cannot be sent to MPD".to_owned());
    }
    let mut quoted = String::with_capacity(argument.len() + 2);
    quoted.push('"');
    for character in argument.chars() {
        if matches!(character, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    Ok(quoted)
}

/// One line from the server, without its line end.
fn line<R: BufRead>(reader: &mut R) -> Result<String, String> {
    let mut text = String::new();
    if reader.read_line(&mut text).map_err(err)? == 0 {
        return Err("the server closed the connection".to_owned());
    }
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}

/// Reads a command's answer up to its `OK`; an `ACK` line is the error.
fn answer<R: BufRead>(reader: &mut R) -> Result<(), String> {
    loop {
        let reply = line(reader)?;
        if reply == "OK" {
            return Ok(());
        }
        if reply.starts_with("ACK") {
            return Err(reply);
        }
    }
}

fn send<S: Read + Write>(reader: &mut BufReader<S>, command: &str) -> Result<(), String> {
    reader.get_mut().write_all(command.as_bytes()).map_err(err)
}

fn converse<S: Read + Write>(
    stream: S,
    password: Option<&str>,
    dir: Option<&str>,
) -> Result<(), String> {
    let mut reader = BufReader::new(stream);
    let greeting = line(&mut reader)?;
    if !greeting.starts_with("OK MPD") {
        return Err(format!("not an MPD server (it said {greeting:?})"));
    }
    if let Some(password) = password {
        send(&mut reader, &format!("password {}\n", quote(password)?))?;
        answer(&mut reader)?;
    }
    let command = match dir {
        Some(dir) => format!("update {}\n", quote(dir)?),
        None => "update\n".to_owned(),
    };
    send(&mut reader, &command)?;
    // `updating_db: <job>` comes before the `OK`.
    answer(&mut reader)
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use super::*;

    /// A fake MPD: greets, then answers each command with the next canned reply. Records the
    /// commands it received.
    fn fake_mpd(
        greeting: &'static str,
        replies: Vec<&'static str>,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let received = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&received);
        std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream);
            reader.get_mut().write_all(greeting.as_bytes()).unwrap();
            for reply in replies {
                let mut command = String::new();
                if reader.read_line(&mut command).unwrap_or(0) == 0 {
                    return;
                }
                log.lock().unwrap().push(command.trim_end().to_owned());
                reader.get_mut().write_all(reply.as_bytes()).unwrap();
            }
        });
        (address, received)
    }

    #[test]
    fn mpd_is_told_to_update_a_folder() {
        let (address, received) = fake_mpd("OK MPD 0.23.5\n", vec!["updating_db: 7\nOK\n"]);
        update(&address, None, Some("Artist/Album (1997)")).unwrap();
        assert_eq!(
            *received.lock().unwrap(),
            [r#"update "Artist/Album (1997)""#]
        );
    }

    #[test]
    fn the_password_comes_first_and_quotes_are_escaped() {
        let (address, received) = fake_mpd("OK MPD 0.23.5\n", vec!["OK\n", "updating_db: 1\nOK\n"]);
        update(&address, Some(r#"pa"ss\word"#), Some(r#"AC"DC\Back"#)).unwrap();
        assert_eq!(
            *received.lock().unwrap(),
            [
                r#"password "pa\"ss\\word""#.to_owned(),
                r#"update "AC\"DC\\Back""#.to_owned()
            ]
        );
    }

    #[test]
    fn without_a_folder_the_whole_database_is_updated() {
        let (address, received) = fake_mpd("OK MPD 0.23.5\n", vec!["updating_db: 2\nOK\n"]);
        update(&address, None, None).unwrap();
        assert_eq!(*received.lock().unwrap(), ["update"]);
    }

    #[test]
    fn a_refusal_is_the_error() {
        let (address, _) = fake_mpd(
            "OK MPD 0.23.5\n",
            vec!["ACK [3@0] {password} incorrect password\n"],
        );
        assert_eq!(
            update(&address, Some("wrong"), None).unwrap_err(),
            "ACK [3@0] {password} incorrect password"
        );
        let (address, _) = fake_mpd(
            "OK MPD 0.23.5\n",
            vec!["ACK [50@0] {update} Directory not found\n"],
        );
        assert_eq!(
            update(&address, None, Some("Nope")).unwrap_err(),
            "ACK [50@0] {update} Directory not found"
        );
    }

    #[test]
    fn something_that_is_not_mpd_is_refused() {
        let (address, received) = fake_mpd("SSH-2.0-OpenSSH\n", vec!["OK\n"]);
        let error = update(&address, None, None).unwrap_err();
        assert!(error.starts_with("not an MPD server"), "{error}");
        assert!(received.lock().unwrap().is_empty());
    }

    #[test]
    fn a_line_break_in_a_path_is_never_sent() {
        let (address, received) = fake_mpd("OK MPD 0.23.5\n", vec!["OK\n"]);
        let error = update(&address, None, Some("a\nclear")).unwrap_err();
        assert!(error.contains("line break"), "{error}");
        assert!(received.lock().unwrap().is_empty());
    }

    #[test]
    fn a_closed_port_is_an_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        drop(listener);
        assert!(update(&address, None, None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn mpd_is_reached_over_a_unix_socket() {
        let dir = std::env::temp_dir().join(format!("tagcore-mpd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("mpd.sock");
        let _ = std::fs::remove_file(&socket);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            reader.get_mut().write_all(b"OK MPD 0.23.5\n").unwrap();
            let mut command = String::new();
            reader.read_line(&mut command).unwrap();
            reader.get_mut().write_all(b"updating_db: 1\nOK\n").unwrap();
            command
        });
        update(socket.to_str().unwrap(), None, Some("Dir")).unwrap();
        assert_eq!(server.join().unwrap(), "update \"Dir\"\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_folder_is_named_relative_to_the_music_dir() {
        let library = Path::new("/srv/library");
        let imported = Path::new("/srv/library/Artist/Album (1997)");
        assert_eq!(
            path(None, library, imported).as_deref(),
            Some("Artist/Album (1997)")
        );
        assert_eq!(
            path(Some(&PathBuf::from("/srv")), library, imported).as_deref(),
            Some("library/Artist/Album (1997)")
        );
        assert_eq!(path(Some(Path::new("/music")), library, imported), None);
        // The library itself is the whole database.
        assert_eq!(path(None, library, library), None);
        // A sibling that merely shares a name prefix is not inside.
        assert_eq!(path(None, library, Path::new("/srv/library2/Artist")), None);
    }
}
