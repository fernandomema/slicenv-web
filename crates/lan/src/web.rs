//! wasm32: у браузері немає ні TCP/UDP, ні MQTT/FTPS у LAN — транспорт замінено заглушками,
//! які повертають зрозумілу помилку. Типи (`Discovered`, `LanEvent`…) лишаються тими самими,
//! щоб код застосунку не розгалужувався.
pub mod tls {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum TlsProblem {
        BadEncoding,
        NotYetValid,
        Expired,
        UnknownIssuer,
        NotCa,
        UnsupportedSignature,
        SerialMismatch,
    }

    impl std::fmt::Display for TlsProblem {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{self:?}")
        }
    }
}

fn unsupported() -> crate::LanError {
    crate::LanError::Protocol("LAN недоступний у браузері".into())
}

pub mod discovery {
    use std::{net::IpAddr, sync::mpsc, time::Duration};

    pub const DISCOVERY_PORT: u16 = 2021;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Discovered {
        pub serial: String,
        pub ip: IpAddr,
        pub name: String,
        pub model: String,
        pub connect: Option<String>,
        pub bind: Option<String>,
        pub version: Option<String>,
        pub signal: Option<i32>,
    }

    impl Discovered {
        pub fn lan_only(&self) -> bool {
            self.connect.as_deref() == Some("lan")
        }
    }

    pub struct Discovery;

    impl Discovery {
        pub fn start() -> std::io::Result<(Self, mpsc::Receiver<Discovered>)> {
            Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "LAN недоступний у браузері"))
        }
    }

    pub fn discover(_timeout: Duration) -> std::io::Result<Vec<Discovered>> {
        Ok(Vec::new())
    }
}

pub mod mqtt {
    use std::{sync::mpsc, time::Duration};

    use cloud::{Control, ControlContext, PrinterStatus};
    use serde_json::Value;

    use crate::{error::Result, print::PrintJob, store::LanPrinter, LanError};

    pub const MQTT_PORT: u16 = 8883;
    pub const USERNAME: &str = "bblp";
    pub const PUSHALL_MIN_INTERVAL: Duration = Duration::from_secs(3);

    #[derive(Debug)]
    pub enum LanEvent {
        Connected,
        Status(Box<PrinterStatus>),
        Message(Value),
        Rejected(LanError),
        Disconnected(LanError),
    }

    pub struct LanClient;

    impl LanClient {
        pub fn connect(_printer: &LanPrinter) -> Result<(Self, mpsc::Receiver<LanEvent>)> {
            Err(super::unsupported())
        }
        pub fn serial(&self) -> &str {
            ""
        }
        pub fn is_connected(&self) -> bool {
            false
        }
        pub fn request_status(&self) -> Result<bool> {
            Err(super::unsupported())
        }
        pub fn request_version(&self) -> Result<()> {
            Err(super::unsupported())
        }
        pub fn control(&self, _control: Control, _ctx: &ControlContext) -> Result<()> {
            Err(super::unsupported())
        }
        pub fn start_print(&self, _job: &PrintJob) -> Result<()> {
            Err(super::unsupported())
        }
        pub fn disconnect(&self) {}
    }
}

pub mod ftps {
    use std::{path::Path, sync::atomic::AtomicBool};

    use crate::{error::Result, store::LanPrinter};

    pub fn check_login(_printer: &LanPrinter) -> Result<()> {
        Err(super::unsupported())
    }

    pub fn upload(
        _printer: &LanPrinter,
        _local: &Path,
        _remote: &str,
        _progress: &mut dyn FnMut(u64, u64),
        _cancel: &AtomicBool,
    ) -> Result<()> {
        Err(super::unsupported())
    }
}

pub mod camera {
    use crate::{error::Result, store::LanPrinter};

    pub const CAMERA_PORT: u16 = 6000;

    pub fn has_jpeg_camera(model: &str) -> bool {
        matches!(model, "N2S" | "N1" | "C11" | "C12")
    }

    pub struct CameraStream;

    impl CameraStream {
        pub fn open(_printer: &LanPrinter) -> Result<Self> {
            Err(super::unsupported())
        }
        pub fn next_frame(&mut self) -> Result<Vec<u8>> {
            Err(super::unsupported())
        }
    }
}
