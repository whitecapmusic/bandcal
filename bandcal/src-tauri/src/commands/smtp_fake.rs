//! Lokaler SMTP-Testserver (SEC-13). Wird nur im Testbuild eingebunden.
//!
//! Lauscht auf `127.0.0.1` mit freiem Port und bedient jede Verbindung in einem
//! eigenen Thread, denn der Pool von lettre hält mehrere Verbindungen
//! gleichzeitig offen. `Drop` schliesst alle Sockets und beendet die Threads.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Verhalten des Servers gegenüber jeder Verbindung.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Nimmt alles an.
    Normal,
    /// Nimmt die Verbindung an und sendet nicht einmal die Begrüssung.
    SilentAfterConnect,
    /// Liest die Nachricht vollständig und antwortet dann nie mehr.
    SilentAfterData,
    /// Lehnt diese Empfängeradresse mit 550 ab.
    Reject(String),
    /// Beantwortet NOOP mit einem Fehler.
    RejectNoop,
    /// Antwortet auf die Nachricht an eine Adresse aus `recipients` nie, mit
    /// `late_reply` erst nach dieser Zeit. `reject` wird mit 550 abgelehnt.
    Hang {
        recipients: Vec<String>,
        late_reply: Option<Duration>,
        reject: Option<String>,
    },
}

#[derive(Default)]
struct Record {
    connections: usize,
    first_connection: Option<Instant>,
    recipients: Vec<String>,
    /// (Nummer der Verbindung, Adresse) je `RCPT TO`.
    by_connection: Vec<(usize, String)>,
    messages: Vec<String>,
    /// Klone aller Sockets, damit `Drop` die lesenden Threads wecken kann.
    streams: Vec<TcpStream>,
    stopped: bool,
}

pub(crate) struct SmtpFake {
    port: u16,
    record: Arc<Mutex<Record>>,
}

impl SmtpFake {
    pub(crate) fn start(mode: Mode) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake SMTP server");
        let port = listener.local_addr().expect("local addr").port();
        let record = Arc::new(Mutex::new(Record::default()));
        let shared = Arc::clone(&record);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let connection = {
                    let mut r = shared.lock().unwrap();
                    if r.stopped {
                        break;
                    }
                    r.connections += 1;
                    r.first_connection.get_or_insert_with(Instant::now);
                    r.streams.push(stream.try_clone().expect("clone socket"));
                    r.connections
                };
                let mode = mode.clone();
                let record = Arc::clone(&shared);
                std::thread::spawn(move || {
                    // Ein abgebrochener Socket beendet nur diese Verbindung.
                    let _ = serve(stream, connection, &mode, &record);
                });
            }
        });
        Self { port, record }
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// Zeitpunkt der ersten angenommenen Verbindung. Laufzeiten ab hier
    /// enthalten kein Warten auf die prozessweite Versandsperre.
    pub(crate) fn first_connection(&self) -> Option<Instant> {
        self.record.lock().unwrap().first_connection
    }

    pub(crate) fn connections(&self) -> usize {
        self.record.lock().unwrap().connections
    }

    /// Jede Adresse aus einem `RCPT TO`, auch abgelehnte.
    pub(crate) fn recipients(&self) -> Vec<String> {
        self.record.lock().unwrap().recipients.clone()
    }

    /// Wie [`Self::recipients`], dazu die Nummer der Verbindung.
    pub(crate) fn recipients_by_connection(&self) -> Vec<(usize, String)> {
        self.record.lock().unwrap().by_connection.clone()
    }

    /// Jede vollständig über `DATA` empfangene Nachricht.
    pub(crate) fn messages(&self) -> Vec<String> {
        self.record.lock().unwrap().messages.clone()
    }
}

impl Drop for SmtpFake {
    fn drop(&mut self) {
        {
            let mut r = self.record.lock().unwrap();
            r.stopped = true;
            for stream in &r.streams {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        // Weckt den Thread in `accept`.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

/// Liest und verwirft, bis die Gegenseite oder `Drop` den Socket schliesst.
fn stay_silent(reader: &mut impl BufRead) -> std::io::Result<()> {
    let mut sink = String::new();
    loop {
        sink.clear();
        if reader.read_line(&mut sink)? == 0 {
            return Ok(());
        }
    }
}

fn serve(
    stream: TcpStream,
    connection: usize,
    mode: &Mode,
    record: &Mutex<Record>,
) -> std::io::Result<()> {
    let mut out = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    if *mode == Mode::SilentAfterConnect {
        return stay_silent(&mut reader);
    }
    let mut reply = |text: &str| out.write_all(format!("{text}\r\n").as_bytes());
    reply("220 fake ESMTP")?;

    let mut line = String::new();
    let mut recipient = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let command = line.trim_end().to_string();
        let upper = command.to_ascii_uppercase();
        if upper.starts_with("EHLO") {
            reply("250-fake\r\n250-8BITMIME\r\n250-SMTPUTF8\r\n250 AUTH PLAIN LOGIN")?;
        } else if upper.starts_with("AUTH PLAIN") {
            reply("235 2.7.0 ok")?;
        } else if upper.starts_with("AUTH LOGIN") {
            for prompt in ["334 VXNlcm5hbWU6", "334 UGFzc3dvcmQ6"] {
                reply(prompt)?;
                line.clear();
                reader.read_line(&mut line)?;
            }
            reply("235 2.7.0 ok")?;
        } else if upper.starts_with("RCPT TO:") {
            let address = command
                .split_once('<')
                .and_then(|(_, rest)| rest.split_once('>'))
                .map_or("", |(address, _)| address)
                .to_string();
            {
                let mut r = record.lock().unwrap();
                r.recipients.push(address.clone());
                r.by_connection.push((connection, address.clone()));
            }
            recipient.clone_from(&address);
            match mode {
                Mode::Reject(rejected) if *rejected == address => {
                    reply(&format!("550 5.1.1 <{address}> unbekannt"))?
                }
                Mode::Hang {
                    reject: Some(rejected),
                    ..
                } if *rejected == address => reply(&format!("550 5.1.1 <{address}> unbekannt"))?,
                _ => reply("250 ok")?,
            }
        } else if upper == "DATA" {
            reply("354 los")?;
            let mut message = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line)? == 0 {
                    return Ok(());
                }
                if line == ".\r\n" {
                    break;
                }
                // Punkt-Verdopplung nach RFC 5321 zurücknehmen.
                message.push_str(line.strip_prefix('.').unwrap_or(&line));
            }
            record.lock().unwrap().messages.push(message);
            if *mode == Mode::SilentAfterData {
                return stay_silent(&mut reader);
            }
            if let Mode::Hang {
                recipients,
                late_reply,
                ..
            } = mode
            {
                if recipients.contains(&recipient) {
                    match late_reply {
                        Some(delay) => std::thread::sleep(*delay),
                        None => return stay_silent(&mut reader),
                    }
                }
            }
            reply("250 2.0.0 angenommen")?;
        } else if upper == "NOOP" && *mode == Mode::RejectNoop {
            reply("500 5.5.1 nein")?;
        } else if upper == "QUIT" {
            return reply("221 bye");
        } else {
            reply("250 ok")?;
        }
    }
}
