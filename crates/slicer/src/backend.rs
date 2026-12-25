//! Абстракція нарізання без процесів (веб-порт, docs/WEB-PORT.md). Наявний `cli`/`Engine`
//! запускає Orca/Bambu Studio як процес — у браузері це неможливо. Тут — той самий
//! контракт для двох бекендів: віддалений HTTP-сервер і WASM-рушій (JoshTheDerf/orcaslicer-wasm).
//! Це лише схема й заглушки: нічого не нарізає.
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// Завдання нарізання; поля 1:1 з «Job JSON» контракту cubbyslicer (docs/ENGINE-CONTRACT.md).
/// `config` — повністю розкритий плоский конфіг (printer+filament+process), мають бути рядки/масиви.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SliceJob {
    pub config: serde_json::Map<String, serde_json::Value>,
    pub objects: Vec<JobObject>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobObject {
    pub name: String,
    /// float32 xyz, послідовно (у blob йдуть вершини, потім u32-трійки індексів).
    pub vertices: Vec<f32>,
    pub indices: Vec<u32>,
    /// Колонко-мажорна 4x4, мм, координати столу.
    pub transform: [f32; 16],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SliceOutput {
    pub gcode: Vec<u8>,
    /// Звіт рушія (час, філамент, попередження) як є.
    pub report: serde_json::Value,
}

/// Бекенд нарізання, що не потребує процесів. `progress` — відсотки 0–100.
pub trait SliceBackend {
    async fn slice(&self, job: &SliceJob, progress: &mut dyn FnMut(f32, &str)) -> Result<SliceOutput>;
}

/// Віддалений сервер: `POST {base}/slice` з multipart (`job` = JSON, `blob` = меші),
/// відповідь — `application/octet-stream` G-code + заголовок `X-Slice-Report` (JSON).
/// Сервер у цьому репозиторії не реалізовано.
pub struct RemoteHttp {
    pub base_url: String,
}

impl SliceBackend for RemoteHttp {
    async fn slice(&self, _job: &SliceJob, _p: &mut dyn FnMut(f32, &str)) -> Result<SliceOutput> {
        bail!("RemoteHttp({}): заглушка — потрібен fetch (web-sys) і сервер", self.base_url)
    }
}

/// WASM-рушій у воркері: `cs_slice(job_json, blob)` з orcaslicer-wasm v0.2.0.
/// Не підключено: див. docs/WEB-PORT.md (розкриття профілів, 8,6 МБ wasm + 19 МБ профілів).
pub struct WasmOrca;

impl SliceBackend for WasmOrca {
    async fn slice(&self, _job: &SliceJob, _p: &mut dyn FnMut(f32, &str)) -> Result<SliceOutput> {
        bail!("WasmOrca: заглушка")
    }
}
