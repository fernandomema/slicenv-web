//! Веб-порт в'ювера slicenv: wgpu/WebGPU рендерить поза екраном, кадр (BGRA) копіюється
//! у 2D-canvas. Вікно/UI тут немає — лише камера, завантаження STL/3MF і кадр.
#![cfg(target_arch = "wasm32")]

use viewer::{Camera, Renderer};
use wasm_bindgen::{Clamped, prelude::*};
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, ImageData};

fn js<E: std::fmt::Display>(e: E) -> JsValue {
    JsValue::from_str(&format!("{e:#}"))
}

thread_local! { static ERRORS: std::cell::RefCell<Vec<String>> = Default::default(); }

#[wasm_bindgen]
pub struct Viewport {
    renderer: Renderer,
    camera: Camera,
    ctx: CanvasRenderingContext2d,
    canvas: HtmlCanvasElement,
    dirty: bool,
    last: String,
}

#[wasm_bindgen]
impl Viewport {
    /// Створює WebGPU-рендерер. Помилка, якщо браузер не дає `navigator.gpu`/адаптер.
    pub async fn create(canvas: HtmlCanvasElement) -> Result<Viewport, JsValue> {
        console_error_panic_hook::set_once();
        let renderer = Renderer::new_async().await.map_err(js)?;
        // Помилки валідації wgpu у вебі інакше губляться (кадр просто лишається нульовим).
        renderer.device().on_uncaptured_error(std::sync::Arc::new(|e: wgpu::Error| {
            let msg = format!("wgpu: {e}");
            web_sys::console::error_1(&msg.clone().into());
            ERRORS.with(|v| v.borrow_mut().push(msg));
        }));
        let ctx = canvas
            .get_context("2d")?
            .ok_or("немає 2d-контексту")?
            .dyn_into::<CanvasRenderingContext2d>()?;
        Ok(Viewport { renderer, camera: Camera::default(), ctx, canvas, dirty: true, last: String::new() })
    }

    pub fn adapter(&self) -> String {
        self.renderer.adapter_summary()
    }

    /// Завантажує .stl/.3mf з байтів; повертає короткий опис. Показує першу пластину.
    pub fn load(&mut self, name: &str, bytes: &[u8]) -> Result<String, JsValue> {
        let plates = viewer::load_model_bytes(name, bytes).map_err(js)?;
        let plate = plates.first().ok_or("модель без пластин")?;
        self.renderer.set_mesh(&plate.mesh);
        self.camera.frame(plate.mesh.bounds());
        self.dirty = true;
        Ok(format!("{} пластин, {} трикутників", plates.len(), plate.mesh.triangle_count()))
    }

    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.camera.orbit(dx, dy);
        self.dirty = true;
    }

    pub fn pan(&mut self, dx: f32, dy: f32) {
        self.camera.pan(dx, dy);
        self.dirty = true;
    }

    pub fn zoom(&mut self, amount: f32) {
        self.camera.zoom(amount);
        self.dirty = true;
    }

    /// Викликати з requestAnimationFrame: забирає готовий кадр і подає новий, якщо камера змінилась.
    pub fn tick(&mut self) -> Result<(), JsValue> {
        if let Some(frame) = self.renderer.poll_frame().map_err(js)? {
            let nz = frame.pixels.iter().filter(|b| **b != 0).count();
            self.last = format!("frame {}x{} nonzero_bytes={nz}", frame.width, frame.height);
            let mut rgba = frame.pixels.clone();
            rgba.chunks_exact_mut(4).for_each(|p| p.swap(0, 2)); // BGRA -> RGBA
            let image = ImageData::new_with_u8_clamped_array_and_sh(Clamped(&rgba), frame.width, frame.height)?;
            self.ctx.put_image_data(&image, 0.0, 0.0)?;
            self.renderer.release_ready();
        }
        if self.dirty
            && self
                .renderer
                .submit_frame(self.canvas.width(), self.canvas.height(), &self.camera)
                .map_err(js)?
        {
            self.dirty = false;
        }
        Ok(())
    }

    pub fn debug(&self) -> String {
        format!("pending={} dirty={} {} errors={:?}", self.renderer.has_pending_frame(), self.dirty, self.last, ERRORS.with(|v| v.borrow().clone()))
    }

    pub fn invalidate(&mut self) {
        self.dirty = true;
    }
}
