//! Minimal client for QMP, QEMU's JSON control protocol.

use std::{
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Error, Result, anyhow, bail};
use serde_json::{Value, json};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const REPLY_TIMEOUT: Duration = Duration::from_secs(3);

/// The name of a USB device in QEMU.
pub(crate) fn usb_id(vendor: u16, product: u16) -> String {
    format!("usb-{vendor:04x}-{product:04x}")
}

pub struct Qmp {
    stream: BufReader<TcpStream>,
    /// The device that QEMU removed last.
    deleted: Option<Value>,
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
            deleted: None,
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

    /// Gives macOS the USB device with these numbers, now or when it is plugged
    /// in. It can be there already.
    pub fn add_usb(&mut self, vendor: u16, product: u16) -> Result<()> {
        let request = json!({ "execute": "device_add", "arguments": {
            "driver": "usb-host",
            "id": usb_id(vendor, product),
            "bus": "usb.0",
            "vendorid": vendor,
            "productid": product,
        } });
        match self.ask(request)? {
            // QEMU has no error class for this.
            Err(error) if !describes(&error, "Duplicate device ID") => {
                Err(refusal("device_add", &error))
            }
            _ => Ok(()),
        }
    }

    /// Takes the USB device with these numbers away from macOS. QEMU has closed
    /// it when this returns. It can be gone already.
    pub fn remove_usb(&mut self, vendor: u16, product: u16) -> Result<()> {
        let id = usb_id(vendor, product);
        let request = json!({ "execute": "device_del", "arguments": { "id": id } });
        self.deleted = None;
        if let Err(error) = self.ask(request)? {
            if error["class"] == "DeviceNotFound" {
                return Ok(());
            }
            return Err(refusal("device_del", &error));
        }
        // The event can come before the answer or after it.
        while self.deleted.as_ref().is_none_or(|it| *it != id) {
            let event = self.read()?;
            self.note(event);
        }
        Ok(())
    }

    fn send(&mut self, command: &str, request: Value) -> Result<Value> {
        self.ask(request)?.map_err(|error| refusal(command, &error))
    }

    /// The inner error is QEMU's own answer.
    fn ask(&mut self, request: Value) -> Result<Result<Value, Value>> {
        let line = format!("{request}\n");
        self.stream.get_mut().write_all(line.as_bytes())?;
        loop {
            let mut reply = self.read()?;
            if let Some(value) = reply.get_mut("return") {
                return Ok(Ok(value.take()));
            }
            if let Some(error) = reply.get_mut("error") {
                return Ok(Err(error.take()));
            }
            // Anything else is an event, which can arrive at any time.
            self.note(reply);
        }
    }

    fn note(&mut self, mut event: Value) {
        if event["event"] == "DEVICE_DELETED" {
            self.deleted = Some(event["data"]["device"].take());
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

fn describes(error: &Value, text: &str) -> bool {
    error["desc"].as_str().is_some_and(|it| it.contains(text))
}

fn refusal(command: &str, error: &Value) -> Error {
    anyhow!("QEMU refused {command}: {}", error["desc"])
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        net::TcpListener,
        sync::mpsc::{self, Receiver},
        thread,
    };

    fn server(replies: &'static [&'static str]) -> u16 {
        recording_server(replies).0
    }

    /// Also passes on the requests that it gets.
    pub(crate) fn recording_server(replies: &'static [&'static str]) -> (u16, Receiver<Value>) {
        let (sender, requests) = mpsc::channel();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut stream = BufReader::new(stream);
            for (index, reply) in replies.iter().enumerate() {
                if index > 0 {
                    let mut line = String::new();
                    stream.read_line(&mut line).unwrap();
                    let _ = sender.send(serde_json::from_str(&line).unwrap_or_default());
                }
                writeln!(stream.get_mut(), "{reply}").unwrap();
            }
        });
        (port, requests)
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
    fn adds_and_removes_usb_devices() {
        let (port, requests) = recording_server(&[
            r#"{"QMP":{}}"#,
            r#"{"return":{}}"#,
            r#"{"return":{}}"#,
            r#"{"error":{"class":"GenericError","desc":"Duplicate device ID 'usb-ffff-000a'"}}"#,
            r#"{"error":{"class":"GenericError","desc":"nope"}}"#,
            "{\"event\":\"DEVICE_DELETED\",\"data\":{\"device\":\"usb-ffff-000a\"}}\n{\"return\":{}}",
            "{\"return\":{}}\n{\"event\":\"DEVICE_DELETED\",\"data\":{\"device\":\"usb-ffff-000a\"}}",
            r#"{"error":{"class":"DeviceNotFound","desc":"Device 'usb-ffff-000a' not found"}}"#,
            r#"{"error":{"class":"GenericError","desc":"nope"}}"#,
        ]);
        let mut qmp = Qmp::connect(port).unwrap().unwrap();
        qmp.add_usb(0xffff, 10).unwrap();
        qmp.add_usb(0xffff, 10).unwrap();
        let error = qmp.add_usb(0xffff, 10).unwrap_err().to_string();
        assert!(error.contains("nope"));
        for _ in 0..3 {
            qmp.remove_usb(0xffff, 10).unwrap();
        }
        assert!(qmp.remove_usb(0xffff, 10).is_err());

        let requests: Vec<_> = requests.iter().collect();
        assert_eq!(
            requests[1]["arguments"],
            json!({ "driver": "usb-host", "id": "usb-ffff-000a", "bus": "usb.0",
                "vendorid": 65535, "productid": 10 })
        );
        assert_eq!(
            requests[4],
            json!({ "execute": "device_del", "arguments": { "id": "usb-ffff-000a" } })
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
