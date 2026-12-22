//! Minimal client for QMP, QEMU's JSON control protocol.

use std::{
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const REPLY_TIMEOUT: Duration = Duration::from_secs(3);

pub struct Qmp {
    stream: BufReader<TcpStream>,
}

impl Qmp {
    /// Returns `None` when nothing listens on the port, so the VM is off.
    pub fn connect(port: u16) -> Result<Option<Self>> {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let Ok(stream) = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) else {
            return Ok(None);
        };
        stream.set_read_timeout(Some(REPLY_TIMEOUT))?;
        stream.set_write_timeout(Some(REPLY_TIMEOUT))?;
        let mut qmp = Self {
            stream: BufReader::new(stream),
        };
        if qmp.read()?.get("QMP").is_none() {
            bail!("port {port} is used by another program");
        }
        qmp.execute("qmp_capabilities")?;
        Ok(Some(qmp))
    }

    pub fn execute(&mut self, command: &str) -> Result<Value> {
        self.send(command, json!({ "execute": command }))
    }

    /// Saves the VM's screen as a PPM picture.
    pub fn save_screen(&mut self, path: &Path) -> Result<()> {
        let request = json!({ "execute": "screendump", "arguments": { "filename": path } });
        self.send("screendump", request).map(drop)
    }

    /// Presses keys together, then releases them. Uses QEMU key names.
    pub fn press(&mut self, keys: &[&str]) -> Result<()> {
        let keys: Vec<_> = keys
            .iter()
            .map(|key| json!({ "type": "qcode", "data": key }))
            .collect();
        let request = json!({ "execute": "send-key", "arguments": { "keys": keys } });
        self.send("send-key", request).map(drop)
    }

    fn send(&mut self, command: &str, request: Value) -> Result<Value> {
        let line = format!("{request}\n");
        self.stream.get_mut().write_all(line.as_bytes())?;
        loop {
            let mut reply = self.read()?;
            if let Some(value) = reply.get_mut("return") {
                return Ok(value.take());
            }
            if let Some(error) = reply.get("error") {
                bail!("QEMU refused {command}: {}", error["desc"]);
            }
            // Anything else is an event, which can arrive at any time.
        }
    }

    fn read(&mut self) -> Result<Value> {
        let mut line = String::new();
        let count = self
            .stream
            .read_line(&mut line)
            .context("QEMU did not answer")?;
        if count == 0 {
            bail!("QEMU closed the connection");
        }
        serde_json::from_str(&line).context("unexpected answer on the control port")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, thread};

    fn server(replies: &'static [&'static str]) -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut stream = BufReader::new(stream);
            for (index, reply) in replies.iter().enumerate() {
                if index > 0 {
                    stream.read_line(&mut String::new()).unwrap();
                }
                writeln!(stream.get_mut(), "{reply}").unwrap();
            }
        });
        port
    }

    #[test]
    fn skips_events() {
        let port = server(&[
            r#"{"QMP":{}}"#,
            r#"{"return":{}}"#,
            "{\"event\":\"RESUME\"}\n{\"return\":{\"status\":\"running\"}}",
        ]);
        let mut qmp = Qmp::connect(port).unwrap().unwrap();
        assert_eq!(qmp.execute("query-status").unwrap()["status"], "running");
    }

    #[test]
    fn reports_errors() {
        let port = server(&[
            r#"{"QMP":{}}"#,
            r#"{"return":{}}"#,
            r#"{"error":{"desc":"nope"}}"#,
        ]);
        let mut qmp = Qmp::connect(port).unwrap().unwrap();
        assert!(
            qmp.execute("quit")
                .unwrap_err()
                .to_string()
                .contains("nope")
        );
    }

    #[test]
    fn recognises_other_programs() {
        let port = server(&[r#"{"hello":1}"#]);
        assert!(Qmp::connect(port).is_err());
    }

    #[test]
    fn closed_port_means_off() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        assert!(Qmp::connect(port).unwrap().is_none());
    }
}
