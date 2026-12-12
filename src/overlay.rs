//! Zeigt während `arrange` auf jedem Monitor groß sein Label (`L`, `1`, `2`, ...),
//! damit man sieht, welcher physische Monitor welche Nummer hat.
//!
//! Läuft in einem eigenen Thread als Wayland-Client mit einer Layer-Shell-Fläche
//! pro Monitor. Die Flächen nehmen keine Eingaben an (Klicks gehen durch, die
//! Tastatur bleibt beim Terminal). Ohne Wayland oder Layer-Shell passiert einfach
//! nichts, `arrange` funktioniert dann trotzdem.
//!
//! Die Zeichen werden als 7-Segment-Anzeige gezeichnet, so braucht es keine
//! Schriftart.

use std::{
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::Duration,
};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_registry,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::EventLoop,
        calloop_wayland_source::WaylandSource,
        client::{
            Connection, QueueHandle,
            globals::registry_queue_init,
            protocol::{wl_output, wl_shm, wl_surface},
        },
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        WaylandSurface,
        wlr_layer::{
            KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};

const WIDTH: u32 = 220;
const HEIGHT: u32 = 340;

/// Was angezeigt werden soll
#[derive(Clone, PartialEq, Debug, Default)]
pub struct View {
    /// Monitorname (z.B. "DP-5") -> Label
    pub labels: Vec<(String, char)>,
    /// Der im TUI ausgewählte Monitor (wird farbig hervorgehoben)
    pub selected: Option<String>,
    /// Ausgewählter Monitor wird gerade verschoben
    pub grabbed: bool,
}

struct Shared {
    view: View,
    stop: bool,
}

/// Sperrt auch dann, wenn der andere Thread mal abgestürzt ist (vergiftetes
/// Mutex), damit ein Fehler im Overlay nie `arrange` mitreißt.
fn lock(shared: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

const THREAD_NAME: &str = "hypr_switch-overlay";

/// Schaltet die Panic-Ausgabe für den Overlay-Thread stumm und verhindert, dass
/// ein dort vorher (z.B. von `ratatui::init`) gesetzter Hook greift: der würde
/// das Terminal zurücksetzen, obwohl nur das Overlay betroffen ist. Für alle
/// anderen Threads bleibt der bisherige Hook unverändert.
///
/// Muss nach `ratatui::init` aufgerufen werden.
pub fn silence_overlay_panics() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().name() != Some(THREAD_NAME) {
            previous(info);
        }
    }));
}

/// Läuft, solange der Wert lebt; beim Drop verschwinden die Overlays wieder.
pub struct Overlay {
    shared: Arc<Mutex<Shared>>,
    thread: Option<JoinHandle<()>>,
}

impl Overlay {
    pub fn start(view: View) -> Self {
        let shared = Arc::new(Mutex::new(Shared { view, stop: false }));
        let thread_shared = Arc::clone(&shared);
        // Fehler (kein Wayland, keine Layer-Shell, ...) still ignorieren:
        // Ausgaben würden nur das TUI zerschießen. Ein Panic beendet nur diesen
        // Thread (siehe silence_overlay_panics), nicht das Programm.
        let thread = std::thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(move || {
                let _ = run(&thread_shared);
            })
            // Kann der Thread nicht starten, gibt es eben kein Overlay
            .ok();
        Self { shared, thread }
    }

    pub fn update(&self, view: View) {
        lock(&self.shared).view = view;
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        lock(&self.shared).stop = true;
        // Kurz warten, damit die Overlays sauber verschwinden. Hängt der Thread
        // (z.B. weil der Compositor nicht antwortet), wird er zurückgelassen,
        // statt `arrange` zu blockieren; mit dem Programmende ist er weg.
        if let Some(thread) = self.thread.take() {
            let deadline = std::time::Instant::now() + Duration::from_millis(500);
            while !thread.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Highlight {
    None,
    Selected,
    Grabbed,
}

struct Surface {
    output: wl_output::WlOutput,
    layer: LayerSurface,
    name: String,
    width: u32,
    height: u32,
    configured: bool,
    /// Was zuletzt gezeichnet wurde, um nur bei Änderungen neu zu zeichnen
    drawn: Option<(char, Highlight)>,
}

struct State {
    registry_state: RegistryState,
    output_state: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    pool: SlotPool,
    surfaces: Vec<Surface>,
    /// Ausgänge, deren Fläche der Compositor geschlossen hat: nicht ständig neu
    /// anlegen. Wird ein Monitor neu aktiviert, ist das ein neues WlOutput.
    given_up: Vec<wl_output::WlOutput>,
}

fn run(shared: &Arc<Mutex<Shared>>) -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::connect_to_env()?;
    let (globals, event_queue) = registry_queue_init::<State>(&conn)?;
    let qh = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &qh)?;
    let layer_shell = LayerShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    let pool = SlotPool::new((WIDTH * HEIGHT * 4) as usize, &shm)?;

    let mut state = State {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        layer_shell,
        shm,
        pool,
        surfaces: Vec::new(),
        given_up: Vec::new(),
    };

    let mut event_loop: EventLoop<State> = EventLoop::try_new()?;
    WaylandSource::new(conn.clone(), event_queue)
        .insert(event_loop.handle())
        .map_err(|e| e.error)?;

    loop {
        event_loop.dispatch(Duration::from_millis(30), &mut state)?;
        let view = {
            let shared = lock(shared);
            if shared.stop {
                break;
            }
            shared.view.clone()
        };
        // Auch Monitore, die erst später auftauchen (z.B. weil Hyprland die
        // Startanordnung gerade erst lädt), bekommen ihre Fläche
        state.create_missing_surfaces(&qh, &view);
        state.draw_changed(&view);
        // Gezeichnetes sofort rausschicken, nicht erst beim nächsten Dispatch
        let _ = conn.flush();
    }
    Ok(())
}

impl State {
    fn create_missing_surfaces(&mut self, qh: &QueueHandle<Self>, view: &View) {
        let outputs: Vec<_> = self.output_state.outputs().collect();
        for output in outputs {
            if self.surfaces.iter().any(|s| s.output == output) || self.given_up.contains(&output) {
                continue;
            }
            // Der Name kommt erst etwas nach dem Ausgang selbst an
            let Some(name) = self.output_state.info(&output).and_then(|info| info.name) else {
                continue;
            };
            if !view.labels.iter().any(|(n, _)| *n == name) {
                continue;
            }
            let surface = self.compositor.create_surface(qh);
            // Leere Eingabe-Region: Klicks gehen durch das Overlay hindurch
            if let Ok(region) = Region::new(&self.compositor) {
                surface.set_input_region(Some(region.wl_region()));
            }
            let layer = self.layer_shell.create_layer_surface(
                qh,
                surface,
                Layer::Overlay,
                Some("hypr_switch"),
                Some(&output),
            );
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            layer.set_exclusive_zone(-1);
            layer.set_size(WIDTH, HEIGHT);
            layer.commit();
            self.surfaces.push(Surface {
                output,
                layer,
                name,
                width: WIDTH,
                height: HEIGHT,
                configured: false,
                drawn: None,
            });
        }
    }

    fn draw_changed(&mut self, view: &View) {
        for i in 0..self.surfaces.len() {
            let surface = &self.surfaces[i];
            if !surface.configured {
                continue;
            }
            let Some(label) = view
                .labels
                .iter()
                .find(|(name, _)| *name == surface.name)
                .map(|(_, label)| *label)
            else {
                continue;
            };
            let highlight = match (&view.selected, view.grabbed) {
                (Some(name), true) if *name == surface.name => Highlight::Grabbed,
                (Some(name), false) if *name == surface.name => Highlight::Selected,
                _ => Highlight::None,
            };
            if surface.drawn == Some((label, highlight)) {
                continue;
            }
            self.draw(i, label, highlight);
        }
    }

    fn draw(&mut self, index: usize, label: char, highlight: Highlight) {
        let surface = &mut self.surfaces[index];
        let (width, height) = (surface.width, surface.height);
        let Ok((buffer, canvas)) = self.pool.create_buffer(
            width as i32,
            height as i32,
            width as i32 * 4,
            wl_shm::Format::Argb8888,
        ) else {
            return;
        };
        render(canvas, width, height, label, highlight);

        let wl_surface = surface.layer.wl_surface();
        wl_surface.damage_buffer(0, 0, width as i32, height as i32);
        if buffer.attach_to(wl_surface).is_ok() {
            surface.layer.commit();
            surface.drawn = Some((label, highlight));
        }
    }
}

// --- Zeichnen -------------------------------------------------------------

/// Farbe als ARGB, vormultipliziertes Alpha (so erwartet Wayland Argb8888)
fn argb(a: u8, r: u8, g: u8, b: u8) -> [u8; 4] {
    let pre = |c: u8| (u16::from(c) * u16::from(a) / 255) as u8;
    u32::from_be_bytes([a, pre(r), pre(g), pre(b)]).to_le_bytes()
}

/// Segmente a-g einer 7-Segment-Anzeige:
/// ```text
///  aaa
/// f   b
///  ggg
/// e   c
///  ddd
/// ```
fn segments(label: char) -> &'static str {
    match label {
        '0' => "abcdef",
        '1' => "bc",
        '2' => "abdeg",
        '3' => "abcdg",
        '4' => "bcfg",
        '5' => "acdfg",
        '6' => "acdefg",
        '7' => "abc",
        '8' => "abcdefg",
        '9' => "abcdfg",
        'L' => "def",
        _ => "g",
    }
}

fn render(canvas: &mut [u8], width: u32, height: u32, label: char, highlight: Highlight) {
    let background = argb(0xC0, 0x10, 0x10, 0x10);
    let foreground = match highlight {
        Highlight::None => argb(0xFF, 0xF0, 0xF0, 0xF0),
        Highlight::Selected => argb(0xFF, 0xFF, 0xD7, 0x00),
        Highlight::Grabbed => argb(0xFF, 0x50, 0xDC, 0x64),
    };
    let (w, h) = (width as i32, height as i32);

    let mut fill = |x0: i32, y0: i32, x1: i32, y1: i32, color: [u8; 4]| {
        for y in y0.max(0)..y1.min(h) {
            for x in x0.max(0)..x1.min(w) {
                let i = ((y * w + x) * 4) as usize;
                canvas[i..i + 4].copy_from_slice(&color);
            }
        }
    };

    fill(0, 0, w, h, background);

    // Rahmen in der Hervorhebungsfarbe, damit der ausgewählte Monitor auffällt
    if highlight != Highlight::None {
        let b = 10;
        fill(0, 0, w, b, foreground);
        fill(0, h - b, w, h, foreground);
        fill(0, 0, b, h, foreground);
        fill(w - b, 0, w, h, foreground);
    }

    let m = w / 5; // Rand um die Ziffer
    let t = w / 8; // Segmentdicke
    let (left, right, top, bottom, mid) = (m, w - m, m, h - m, h / 2);
    for segment in segments(label).chars() {
        let (x0, y0, x1, y1) = match segment {
            'a' => (left, top, right, top + t),
            'b' => (right - t, top, right, mid + t / 2),
            'c' => (right - t, mid - t / 2, right, bottom),
            'd' => (left, bottom - t, right, bottom),
            'e' => (left, mid - t / 2, left + t, bottom),
            'f' => (left, top, left + t, mid + t / 2),
            'g' => (left, mid - t / 2, right, mid + t / 2),
            _ => continue,
        };
        fill(x0, y0, x1, y1, foreground);
    }
}

// --- Wayland-Handler --------------------------------------------------------

impl CompositorHandler for State {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn output_destroyed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.surfaces.retain(|s| s.output != output);
        self.given_up.retain(|o| *o != output);
    }
}

impl LayerShellHandler for State {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if let Some(index) = self.surfaces.iter().position(|s| s.layer == *layer) {
            let surface = self.surfaces.remove(index);
            self.given_up.push(surface.output);
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        if let Some(surface) = self.surfaces.iter_mut().find(|s| s.layer == *layer) {
            if configure.new_size.0 > 0 {
                surface.width = configure.new_size.0;
            }
            if configure.new_size.1 > 0 {
                surface.height = configure.new_size.1;
            }
            surface.configured = true;
            // Neu zeichnen (z.B. nach Größenänderung)
            surface.drawn = None;
        }
    }
}

impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}

delegate_registry!(State);
smithay_client_toolkit::delegate_dispatch2!(State);

#[cfg(test)]
mod tests {
    use super::*;

    /// Grobe ASCII-Vorschau: '#' = Vordergrund
    fn ascii(label: char) -> Vec<String> {
        let (w, h) = (22u32, 34u32);
        let mut canvas = vec![0u8; (w * h * 4) as usize];
        render(&mut canvas, w, h, label, Highlight::None);
        let fg = argb(0xFF, 0xF0, 0xF0, 0xF0);
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| {
                        let i = ((y * w + x) * 4) as usize;
                        if canvas[i..i + 4] == fg { '#' } else { '.' }
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn digits_have_expected_segments() {
        // "1": nur rechts, "L": nur links und unten
        let one = ascii('1');
        assert!(one.iter().all(|row| !row[..8].contains('#')));
        let l = ascii('L');
        assert!(l[5].starts_with("....##"));
        assert!(l[28].contains("##############"));
    }

    #[test]
    fn premultiplied_alpha() {
        assert_eq!(argb(0x80, 0xFF, 0x00, 0x00), [0x00, 0x00, 0x80, 0x80]);
    }
}
