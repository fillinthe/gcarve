//! Opening files: the picker (native dialog or the browser's file input) and drag-and-drop, both delivering
//! (name, bytes); load() turns them into the document (.tlp = project, .svg / .dxf = import into the current one).

#[allow(unused_imports)] // a file may only use it under one cfg
use gcarve_ui::i18n;
#[cfg(target_arch = "wasm32")]
use gcarve_ui::webfile::{blob_url, download};
use gcarve_core::document::Document;
use gcarve_core::{dxf, project, svg};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

/// A file to open: picked, dropped or given on the command line.
pub struct Picked {
    pub name: String,
    pub bytes: Vec<u8>,
    /// where it came from (desktop; the web has no paths)
    pub path: Option<PathBuf>,
    /// true = import into the current document (File ▸ Import), false = open (in a new tab unless the current one is empty)
    pub import: bool,
}

pub struct Files {
    tx: Sender<Picked>,
    rx: Receiver<Picked>,
    pub msg_tx: Sender<String>,
    pub msg_rx: Receiver<String>,
    // ---- tagged picks (tool libraries, posts, STL models): (tag, name, bytes), consumed by the dialogs
    aux_tx: Sender<(&'static str, String, Vec<u8>)>,
    pub aux_rx: Receiver<(&'static str, String, Vec<u8>)>,
    /// Save As finished: (document id, chosen path)
    pub saved_tx: Sender<(u64, PathBuf)>,
    pub saved_rx: Receiver<(u64, PathBuf)>,
    /// web, signed out: bringing files in needs a free account (the app sets this every frame)
    pub locked: std::cell::Cell<bool>,
    /// a pick or drop was refused because of `locked` (the app opens the account box)
    pub wants_account: std::cell::Cell<bool>,
}

impl Default for Files {
    fn default() -> Self {
        let (tx, rx) = channel();
        let (msg_tx, msg_rx) = channel();
        let (aux_tx, aux_rx) = channel();
        let (saved_tx, saved_rx) = channel();
        Files { tx, rx, msg_tx, msg_rx, aux_tx, aux_rx, saved_tx, saved_rx, locked: Default::default(), wants_account: Default::default() }
    }
}

impl Files {
    /// Shows the picker; the file arrives later through `poll` (the web picker is asynchronous).
    /// true (and asks for an account) when files can't come in yet
    fn refuse(&self) -> bool {
        if gcarve_ui::store::frozen() {
            return true; // UI tests: no native picker
        }
        if self.locked.get() {
            self.wants_account.set(true);
        }
        self.locked.get()
    }

    pub fn pick(&self, ctx: &eframe::egui::Context, import: bool) {
        if self.refuse() {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        {
            let exts: &[&str] = if import { IMPORT_EXTS } else { OPEN_EXTS };
            let tx = self.tx.clone();
            web_pick(exts, ctx.clone(), self.msg_tx.clone(), move |name, bytes| {
                let _ = tx.send(Picked { name, bytes, path: None, import });
            });
            return;
        }
        #[cfg_attr(target_arch = "wasm32", allow(unreachable_code))]
        let dialog = if import {
            rfd::AsyncFileDialog::new().set_title(i18n::t("Import into this document")).add_filter(i18n::t("All supported"), IMPORT_EXTS).add_filter(i18n::t("Vector files"), VECTOR_EXTS).add_filter(i18n::t("LightBurn project"), &["lbrn2"]).add_filter(i18n::t("GSketch model"), &["gsk"]).add_filter(i18n::t("G-code"), GCODE_EXTS).add_filter(i18n::t("Images to trace"), IMAGE_EXTS).add_filter(i18n::t("3D models"), &["stl", "3mf", "obj"])
        } else {
            rfd::AsyncFileDialog::new().add_filter(i18n::t("All supported"), OPEN_EXTS).add_filter(i18n::t("GCarve project"), &["tlp"]).add_filter(i18n::t("Job template"), &["tlpt"]).add_filter(i18n::t("VCarve project"), &["crv"]).add_filter(i18n::t("Carbide Create project"), &["c2d"]).add_filter(i18n::t("GSketch model"), &["gsk"]).add_filter(i18n::t("Vector files"), VECTOR_EXTS).add_filter(i18n::t("LightBurn project"), &["lbrn2"]).add_filter(i18n::t("G-code"), GCODE_EXTS)
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let task = async move {
            if let Some(f) = dialog.pick_file().await {
                #[cfg(not(target_arch = "wasm32"))]
                let path = Some(f.path().to_path_buf());
                #[cfg(target_arch = "wasm32")]
                let path = None;
                let _ = tx.send(Picked { name: f.file_name(), bytes: f.read().await, path, import });
                ctx.request_repaint();
            }
        };
        #[cfg(target_arch = "wasm32")]
        wasm_bindgen_futures::spawn_local(task);
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || pollster_block_on(task));
    }

    /// Picker for one kind of side file (bit library, post, STL); the file arrives on `aux_rx` with `tag`.
    /// Like `pick_into`, but several files may be chosen at once; each arrives under `tag` on its own.
    /// Several files: each comes back as `tag`, or as `tag_many` when more than one was picked.
    pub fn pick_many_into(&self, ctx: &eframe::egui::Context, filter: &str, exts: &[&str], tag: &'static str, tag_many: &'static str) {
        if self.refuse() {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = filter;
            let tx = self.aux_tx.clone();
            web_pick_files(exts, true, ctx.clone(), self.msg_tx.clone(), move |name, bytes, n| {
                let _ = tx.send((if n > 1 { tag_many } else { tag }, name, bytes));
            });
            return;
        }
        #[cfg_attr(target_arch = "wasm32", allow(unreachable_code))]
        let dialog = rfd::AsyncFileDialog::new().add_filter(filter, exts);
        let tx = self.aux_tx.clone();
        let ctx = ctx.clone();
        let task = async move {
            let fs = dialog.pick_files().await.unwrap_or_default();
            let t = if fs.len() > 1 { tag_many } else { tag };
            for f in fs {
                let _ = tx.send((t, f.file_name(), f.read().await));
            }
            ctx.request_repaint();
        };
        #[cfg(target_arch = "wasm32")]
        wasm_bindgen_futures::spawn_local(task);
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || pollster_block_on(task));
    }

    pub fn pick_into(&self, ctx: &eframe::egui::Context, filter: &str, exts: &[&str], tag: &'static str) {
        if self.refuse() {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = filter;
            let tx = self.aux_tx.clone();
            web_pick(exts, ctx.clone(), self.msg_tx.clone(), move |name, bytes| {
                let _ = tx.send((tag, name, bytes));
            });
            return;
        }
        #[cfg_attr(target_arch = "wasm32", allow(unreachable_code))]
        let dialog = rfd::AsyncFileDialog::new().add_filter(filter, exts);
        let tx = self.aux_tx.clone();
        let ctx = ctx.clone();
        let task = async move {
            if let Some(f) = dialog.pick_file().await {
                let _ = tx.send((tag, f.file_name(), f.read().await));
                ctx.request_repaint();
            }
        };
        #[cfg(target_arch = "wasm32")]
        wasm_bindgen_futures::spawn_local(task);
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || pollster_block_on(task));
    }

    /// Files picked or dropped since the last frame (a drop opens, like the Qt app).
    pub fn poll(&self, ctx: &eframe::egui::Context) -> Vec<Picked> {
        let mut out: Vec<_> = self.rx.try_iter().collect();
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() && self.refuse() {
            return out;
        }
        for f in dropped {
            #[cfg(not(target_arch = "wasm32"))]
            self.open_path(f.path());
            #[cfg(target_arch = "wasm32")]
            {
                let name = f.path().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let tx = self.tx.clone();
                let ctx = ctx.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    if let Ok(bytes) = f.bytes_async().await {
                        let _ = tx.send(Picked { name, bytes, path: None, import: false });
                        ctx.request_repaint();
                    }
                });
            }
        }
        out.extend(self.rx.try_iter().map(|mut f| {
            f.bytes = without_bom(f.bytes);
            f
        }));
        out
    }

    /// Queue a file read from disk (command line, recent files, jobs, drops); `import` = into the current document.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_path(&self, path: &std::path::Path) {
        match std::fs::read(path) {
            Ok(bytes) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let _ = self.tx.send(Picked { name, bytes, path: Some(path.to_path_buf()), import: false });
            }
            Err(e) => {
                let _ = self.msg_tx.send(crate::i18n::tf("Cannot open {p}: {e}", &[("p", &path.display()), ("e", &e)]));
            }
        }
    }

    /// Save As (desktop): native dialog on its own thread; the chosen path comes back on `saved_rx` with `doc`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_project_as(&self, doc: u64, name: &str, bytes: Vec<u8>) {
        if gcarve_ui::store::frozen() {
            return;
        }
        let dialog = rfd::AsyncFileDialog::new().set_file_name(format!("{name}.tlp")).add_filter(i18n::t("GCarve project"), &["tlp"]).add_filter(i18n::t("VCarve project"), &["crv"]);
        let (done, msg) = (self.saved_tx.clone(), self.msg_tx.clone());
        std::thread::spawn(move || {
            let Some(f) = pollster_block_on(dialog.save_file()) else { return };
            let mut p = f.path().to_path_buf();
            if p.extension().is_none() {
                p.set_extension("tlp");
            }
            match std::fs::write(&p, &bytes) {
                Ok(()) => {
                    let _ = done.send((doc, p));
                }
                Err(e) => {
                    let _ = msg.send(crate::i18n::tf("Cannot save {p}: {e}", &[("p", &p.display()), ("e", &e)]));
                }
            }
        });
    }
}

/// File ▸ Open Recent (desktop): newest first, ten at most, kept in the config store.
/// A message with the file's name (or full path) taken out, so it can go to the error log: "report.pdf: Nothing to
/// import" -> "file.pdf: Nothing to import".
pub fn scrub(msg: &str, name: &str) -> String {
    let ext = name.rsplit_once('.').map_or(String::new(), |(_, e)| format!(".{e}"));
    let mut s = msg.to_string();
    for needle in [name, name.rsplit(['/', '\\']).next().unwrap_or(name)] {
        if !needle.is_empty() {
            s = s.replace(needle, &format!("file{ext}"));
        }
    }
    s
}

/// Windows editors (Notepad, Excel's CSV / JSON exports) put a byte-order mark before UTF-8 text; JSON, SVG and DXF
/// readers then fail on the first character (2026-11-21 error log: a bit library "expected value at line 1 column 1").
/// Every picked, dropped or opened file comes through here or `dialogs::mod`'s side-file loop.
pub fn without_bom(mut bytes: Vec<u8>) -> Vec<u8> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bytes.drain(..3);
    }
    bytes
}

/// the largest file the importers are given
const MAX_IMPORT_BYTES: usize = 100 << 20;

pub fn recent() -> Vec<String> {
    let all: Vec<String> = crate::store::load("recent.json").and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    // files moved or deleted since, and the same file under two spellings (relative / absolute), drop out
    let mut seen = std::collections::HashSet::new();
    all.into_iter().filter_map(|p| std::path::absolute(&p).ok()).filter(|p| p.exists()).map(|p| p.to_string_lossy().into_owned()).filter(|p| seen.insert(p.clone())).collect()
}

pub fn add_recent(path: &std::path::Path) -> Vec<String> {
    // screenshot / test runs (GCARVE_SHOT) open scratch files: they don't belong in the user's Recent list
    if std::env::var_os("GCARVE_SHOT").is_some() {
        return recent();
    }
    let p = std::path::absolute(path).unwrap_or(path.to_path_buf()).to_string_lossy().into_owned();
    let mut r = recent();
    r.retain(|x| *x != p);
    r.insert(0, p);
    r.truncate(10);
    crate::store::save("recent.json", &serde_json::to_string(&r).unwrap_or_default());
    r
}

pub fn clear_recent() {
    crate::store::save("recent.json", "[]");
}

/// The browser's own file chooser (web build). rfd's web picker wraps it in a pop-up whose "cancel" handler removes
/// its element a second time after a pick and panics (rfd 0.17.2 wasm.rs:166), which took the app down: this one
/// clicks a hidden <input type=file> and only removes it if it's still there.
#[cfg(target_arch = "wasm32")]
/// Files are read in the browser, never uploaded; past this a big file would just freeze the tab.
#[cfg(target_arch = "wasm32")]
const MAX_PICK_BYTES: f64 = 50.0 * 1024.0 * 1024.0;

#[cfg(target_arch = "wasm32")]
fn web_pick(exts: &[&str], ctx: eframe::egui::Context, msg: Sender<String>, done: impl FnOnce(String, Vec<u8>) + 'static) {
    let done = std::cell::RefCell::new(Some(done));
    web_pick_files(exts, false, ctx, msg, move |name, bytes, _| {
        if let Some(d) = done.borrow_mut().take() {
            d(name, bytes);
        }
    });
}

/// The browser's file chooser; `multiple` lets several files be picked at once, each handed to `done`.
#[cfg(target_arch = "wasm32")]
fn web_pick_files(exts: &[&str], multiple: bool, ctx: eframe::egui::Context, msg: Sender<String>, done: impl Fn(String, Vec<u8>, u32) + 'static) {
    use eframe::wasm_bindgen::{closure::Closure, JsCast};
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
    let Some(input) = doc.create_element("input").ok().and_then(|e| e.dyn_into::<web_sys::HtmlInputElement>().ok()) else { return };
    input.set_type("file");
    input.set_multiple(multiple);
    input.set_accept(&exts.iter().map(|e| format!(".{e}")).collect::<Vec<_>>().join(","));
    let _ = input.style().set_property("display", "none");
    if let Some(b) = doc.body() {
        let _ = b.append_child(&input);
    }
    let remove = {
        let i = input.clone();
        move || {
            if let Some(p) = i.parent_node() {
                let _ = p.remove_child(&i);
            }
        }
    };
    let done = std::rc::Rc::new(done);
    let on_change = {
        let (input, remove) = (input.clone(), remove.clone());
        Closure::<dyn FnMut()>::new(move || {
            let files = input.files();
            remove();
            let Some(files) = files else { return };
            let n = files.length();
            for k in 0..n {
                let Some(file) = files.get(k) else { continue };
                if file.size() > MAX_PICK_BYTES {
                    let _ = msg.send(format!("{} is {:.0} MB: the web app opens files up to 50 MB", file.name(), file.size() / 1048576.0));
                    ctx.request_repaint();
                    continue;
                }
                let (ctx, done) = (ctx.clone(), done.clone());
                wasm_bindgen_futures::spawn_local(async move {
                    if let Ok(buf) = wasm_bindgen_futures::JsFuture::from(file.array_buffer()).await {
                        done(file.name(), js_sys::Uint8Array::new(&buf).to_vec(), n);
                        ctx.request_repaint();
                    }
                });
            }
        })
    };
    let on_cancel = Closure::<dyn FnMut()>::new(remove);
    let _ = input.add_event_listener_with_callback("change", on_change.as_ref().unchecked_ref());
    let _ = input.add_event_listener_with_callback("cancel", on_cancel.as_ref().unchecked_ref());
    on_change.forget(); // ponytail: two small closures per pick stay alive; picks are rare
    on_cancel.forget();
    input.click(); // inside the click's user activation (egui runs the command in the same frame)
}

/// Minimal executor for rfd's future on a desktop thread (it only awaits the native dialog).
#[cfg(not(target_arch = "wasm32"))]
fn pollster_block_on<F: std::future::Future>(f: F) -> F::Output {
    use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
    fn noop(_: *const ()) {}
    fn clone(p: *const ()) -> RawWaker {
        RawWaker::new(p, &VTABLE)
    }
    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
    let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
    let mut cx = Context::from_waker(&waker);
    let mut f = std::pin::pin!(f);
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Save bytes: a native "Save as" dialog, or a browser download on the web. Returns at once; the native dialog
/// runs on its own thread.
pub fn save(name: &str, bytes: Vec<u8>, done: Sender<String>) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = done.send(match download(name, &bytes) { Ok(()) => crate::i18n::tf("Downloaded {name}", &[("name", &name)]), Err(e) => e });
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !gcarve_ui::store::frozen() {
        let dialog = rfd::AsyncFileDialog::new().set_file_name(name);
        let name = name.to_string();
        std::thread::spawn(move || {
            let r = pollster_block_on(dialog.save_file());
            let msg = match r {
                Some(f) => match std::fs::write(f.path(), &bytes) {
                    Ok(()) => crate::i18n::tf("Saved {name}", &[("name", &f.path().display())]),
                    Err(e) => crate::i18n::tf("Cannot save {p}: {e}", &[("p", &name), ("e", &e)]),
                },
                None => String::new(),
            };
            let _ = done.send(msg);
        });
    }
}

/// Opens a file or folder with its default app (folder: the file manager; .html: the browser).
#[cfg(not(target_arch = "wasm32"))]
pub fn open_with_os(path: &std::path::Path) {
    let cmd = if cfg!(target_os = "macos") { "open" } else if cfg!(target_os = "windows") { "explorer" } else { "xdg-open" };
    if !gcarve_ui::store::frozen() {
        let _ = std::process::Command::new(cmd).arg(path).spawn();
    }
}

/// An HTML page in a new browser tab (blob URL, so it can print); Ok(false) = the tab was blocked, downloaded instead.
#[cfg(target_arch = "wasm32")]
pub fn open_html_tab(name: &str, html: &str) -> Result<bool, String> {
    let window = web_sys::window().ok_or(i18n::t("no window"))?;
    let url = blob_url(html.as_bytes(), "text/html;charset=utf-8")?;
    if window.open_with_url_and_target(&url, "_blank").ok().flatten().is_some() {
        return Ok(true); // the tab keeps the blob URL alive: not revoked
    }
    let _ = web_sys::Url::revoke_object_url(&url);
    download(name, html.as_bytes()).map(|_| false)
}

/// Browser downloads, one per file (the desktop writes into the Export dialog's folder: App::write_export)
#[cfg(target_arch = "wasm32")]
pub fn save_many(files: Vec<(String, Vec<u8>)>, done: Sender<String>) {
    let mut names = Vec::new();
    for (n, b) in &files {
        if let Err(e) = download(n, b) {
            let _ = done.send(e);
            return;
        }
        names.push(n.clone());
    }
    let _ = done.send(crate::i18n::tf("Downloaded {name}", &[("name", &names.join(", "))]));
}

/// G-code file extensions File ▸ Open / Import read (dialogs/gimport.rs).
pub const GCODE_EXTS: &[&str] = &["tap", "nc", "gcode", "ngc", "cnc"];
/// drawings read as vectors (the "Vector files" filter)
pub const VECTOR_EXTS: &[&str] = &["svg", "dxf", "dwg", "pdf", "ai", "eps", "plt", "hpgl"];
/// what Import takes (everything Open does but whole projects), and Open
pub const IMPORT_EXTS: &[&str] = &["svg", "dxf", "dwg", "pdf", "ai", "eps", "plt", "hpgl", "lbrn2", "gsk", "stl", "3mf", "obj", "step", "stp", "tap", "nc", "gcode", "ngc", "cnc", "png", "jpg", "jpeg", "webp", "tif", "tiff", "csv"];
pub const OPEN_EXTS: &[&str] = &["tlp", "tlpt", "crv", "c2d", "csv", "svg", "dxf", "dwg", "pdf", "ai", "eps", "plt", "hpgl", "lbrn2", "gsk", "stl", "3mf", "obj", "step", "stp", "tap", "nc", "gcode", "ngc", "cnc", "png", "jpg", "jpeg", "webp", "tif", "tiff", "txt"];
/// Pictures File ▸ Open / Import send to Trace Image (dialogs/trace.rs).
pub const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "tif", "tiff"];

pub enum Loaded {
    /// G-code: the app shows the import dialog (bits confirmed by the user)
    Gcode(String),
    /// a picture: the app shows Trace Image
    Image,
    /// a whole project; the note says what came in (a VCarve file), "" for .tlp
    Project(Box<Document>, String),
    Imported(usize, String), // shapes added, note
    /// a drawing file that holds a 3D model instead (DXF / DWG of 3D faces): the app imports it as a 3D model
    Model,
    Error(String),
}

/// Carbide Create texts: set in the standard font, scaled to the width Carbide Create laid them out to (its fonts
/// aren't in the file), standing on their bottom-left corner; toolpaths holding the text's placeholder id -(k + 1)
/// get its letters.
fn c2d_texts(d: &mut Document, texts: &[gcarve_core::c2d::C2dText]) {
    use gcarve_core::geom::{bounds, Affine, Rect};
    let mut letters: Vec<Vec<i32>> = Vec::new();
    for t in texts {
        let item = gcarve_core::document::TextItem { id: d.next_text_id, text: t.text.clone(), height: 1.0, ..Default::default() };
        let (probe, _) = crate::text::build_text(&item, gcarve_core::geom::pt(0.0, 0.0), None);
        let mut b = Rect::default();
        probe.iter().for_each(|c| b.add_rect(&bounds(c)));
        if probe.is_empty() || b.w() <= 0.0 {
            letters.push(Vec::new());
            continue;
        }
        let k = if t.width > 0.0 { t.width / b.w() } else { 1.0 };
        let item = gcarve_core::document::TextItem { height: k, angle: t.angle, ..item };
        let (glyphs, _) = crate::text::build_text(&item, gcarve_core::geom::pt(0.0, 0.0), None);
        let mut g = Rect::default();
        glyphs.iter().for_each(|c| g.add_rect(&bounds(c)));
        let to = Affine::translate(t.at.x - g.x0, t.at.y - g.y0);
        d.next_text_id += 1;
        let group = d.new_group_id();
        let ids: Vec<i32> = glyphs.iter().map(|c| {
            let id = d.add(gcarve_core::geom::transformed(c, &to), None);
            let s = d.find_mut(id).unwrap();
            (s.text, s.group) = (item.id, group);
            id
        }).collect();
        d.texts.push(item);
        letters.push(ids);
    }
    for op in &mut d.ops {
        op.shape_ids = op.shape_ids.iter().flat_map(|&id| if id < 0 { letters.get((-id - 1) as usize).cloned().unwrap_or_default() } else { vec![id] }).collect();
    }
    d.ops.retain(|o| !o.shape_ids.is_empty());
}

/// AutoCAD .dwg → DXF text for the DXF importer (acadrust; records it can't decode are skipped, not fatal).
/// A damaged file can make the reader ask for petabytes, which aborts the process: on desktop the read runs in a
/// copy of this program (`--dwg-to-dxf`, bytes in on stdin, DXF out on stdout), so the worst case is an error message.
fn dwg_to_dxf(bytes: &[u8]) -> Result<String, String> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((ok, out)) = run_helper("--dwg-to-dxf", bytes) {
        return match ok {
            true => String::from_utf8(out).map_err(|_| i18n::t("This DWG file could not be converted. Save it as DXF and open that.").to_string()),
            false if !out.is_empty() => Err(String::from_utf8_lossy(&out).into_owned()), // the helper's own message
            false => Err(i18n::t("This DWG file looks damaged: reading it failed. Save it as DXF from the program that made it and open that.").into()),
        };
    }
    dwg_to_dxf_inproc(bytes)
}

#[cfg(not(target_arch = "wasm32"))]
const HELPER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);

/// A risky file read done in a copy of this program started with `flag` (bytes in on stdin, the answer on stdout):
/// (it ended well, what it wrote). None = no helper could be started, read in place.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn run_helper(flag: &str, bytes: &[u8]) -> Option<(bool, Vec<u8>)> {
    use std::io::{Read, Write};
    let mut child = std::process::Command::new(helper_exe()?).arg(flag).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().ok()?;
    let (mut input, mut out_pipe) = (child.stdin.take(), child.stdout.take());
    let data = bytes.to_vec();
    let writer = std::thread::spawn(move || input.as_mut().map(|i| i.write_all(&data)));
    // a file the reader never finishes with is given up on: the helper is stopped and the read counts as failed
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = out_pipe.as_mut().map(|o| o.read_to_end(&mut out));
        let _ = tx.send(out);
    });
    let out = rx.recv_timeout(HELPER_DEADLINE);
    if out.is_err() {
        let _ = child.kill();
    }
    let ok = child.wait().is_ok_and(|st| st.success());
    let (_, _) = (writer.join(), reader.join());
    Some((ok && out.is_ok(), out.unwrap_or_default()))
}

/// A text file's characters: UTF-8, or UTF-16 by its byte-order mark or its zero bytes (CorelDRAW and some Windows
/// tools save SVG / DXF that way; read as UTF-8 they held no tags: "Nothing to import").
pub fn text_of(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    let le = match bytes {
        [0xff, 0xfe, ..] => Some(true),
        [0xfe, 0xff, ..] => Some(false),
        [a, 0, b, 0, ..] if *a != 0 && *b != 0 => Some(true),
        [0, a, 0, b, ..] if *a != 0 && *b != 0 => Some(false),
        _ => None,
    };
    match le {
        Some(le) => {
            let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|&c| if le { u16::from_le_bytes(c) } else { u16::from_be_bytes(c) }).collect();
            String::from_utf16_lossy(&units).trim_start_matches('\u{feff}').to_string().into()
        }
        None => String::from_utf8_lossy(bytes),
    }
}

/// File types that come in as a 3D model
pub const MODEL_EXTS: &[&str] = &["stl", "3mf", "obj", "step", "stp"];

/// A 3D model file's triangles: STL / 3MF / OBJ by the engine, STEP through `stepfile`
pub fn model_tris(name: &str, bytes: &[u8]) -> Result<Vec<gcarve_core::relief::Triangle>, String> {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if crate::stepfile::is_step(name, bytes) {
        crate::stepfile::load(bytes)
    } else if ext == "dxf" || ext == "dwg" {
        // a 3D model saved as a drawing: its 3DFACE entities (`load` answers `Loaded::Model` for such a file)
        let text = if ext == "dwg" { dwg_to_dxf(bytes)? } else { text_of(bytes).into_owned() };
        let tris = dxf::faces(&text);
        if tris.is_empty() { Err(i18n::t("no 3D faces in the file").into()) } else { Ok(tris) }
    } else {
        gcarve_core::relief::load_stl(bytes)
    }
}

/// The program to run the DWG read in: this one (in tests only when GCARVE_EXE names the built program).
#[cfg(not(target_arch = "wasm32"))]
fn helper_exe() -> Option<PathBuf> {
    match std::env::var_os("GCARVE_EXE") {
        Some(p) => Some(p.into()),
        None if cfg!(test) => None,
        None => std::env::current_exe().ok(),
    }
}

/// The in-process read (the helper process and the web build use it).
pub(crate) fn dwg_to_dxf_inproc(bytes: &[u8]) -> Result<String, String> {
    let read = std::panic::catch_unwind(|| acadrust::DwgReader::from_stream_with_options(std::io::Cursor::new(bytes), acadrust::DwgReadOptions::failsafe()).read_with_stats())
        .map_err(|_| i18n::t("This DWG file could not be read. Save it as DXF from the program that made it and open that.").to_string())?
        .map_err(|e| crate::i18n::tf("This DWG file could not be read ({e}). Save it as DXF and open that.", &[("e", &e)]))?;
    if !read.stats.record_stream_read {
        return Err(i18n::t("This DWG file looks damaged or isn't a drawing. Save it as DXF and open that.").into());
    }
    let mut out = Vec::new();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| acadrust::DxfWriter::new(&read.document).write_to_writer(&mut out)))
        .map_err(|_| i18n::t("This DWG file could not be converted. Save it as DXF and open that.").to_string())?
        .map_err(|e| format!("DWG: {e}"))?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// DXF text → AutoCAD .dwg (2004 format; acadrust's writer).
pub fn dxf_to_dwg(dxf: &str) -> Result<Vec<u8>, String> {
    std::panic::catch_unwind(|| {
        let mut doc = acadrust::DxfReader::from_reader(std::io::Cursor::new(dxf.as_bytes().to_vec())).and_then(|r| r.read()).map_err(|e| format!("DWG: {e}"))?;
        if doc.version < acadrust::DxfVersion::AC1018 {
            doc.version = acadrust::DxfVersion::AC1018; // R12 / 2000 DWG has no true colour etc.; 2004 opens everywhere
        }
        acadrust::DwgWriter::write_to_vec(&doc).map_err(|e| format!("DWG: {e}"))
    })
    .map_err(|_| i18n::t("Could not write the DWG file. Export DXF instead.").to_string())?
}

/// Start of the message for a refused archive (the app doesn't send that one to the problem log: it is not a fault).
pub const NO_ARCHIVES: &str = "Zip and other archive files are not accepted."; // i18n

/// What a file is when it is an archive (by its ending, or by its first bytes whatever it is called): .zip and
/// friends are refused outright. A .3mf is a zip inside by design and is the one container let through (a 3D model).
fn archive_kind(ext: &str, bytes: &[u8]) -> Option<&'static str> {
    match ext {
        "zip" => return Some("zip"),
        "7z" => return Some("7z"),
        "rar" => return Some("rar"),
        "gz" | "tgz" | "bz2" | "xz" | "tar" => return Some(i18n::t("compressed archive")),
        _ => {}
    }
    let magic = |m: &[u8]| bytes.starts_with(m);
    if magic(b"PK\x03\x04") || magic(b"PK\x05\x06") {
        return (ext != "3mf").then_some("zip");
    }
    if magic(&[0x1f, 0x8b]) || magic(b"7z\xbc\xaf\x27\x1c") || magic(b"Rar!\x1a\x07") {
        return Some(i18n::t("compressed archive"));
    }
    None
}

/// Does this text read as G-code: most of its first 200 lines are G-code words or comments, with a few G0 / G1 moves
fn gcode_like(text: &str) -> bool {
    let (mut lines, mut code, mut moves) = (0, 0, 0);
    for l in text.lines().map(str::trim).filter(|l| !l.is_empty()).take(200) {
        lines += 1;
        let u = l.to_ascii_uppercase();
        let first = u.trim_start_matches(|c: char| c == 'N' || c.is_ascii_digit()).trim_start();
        if u.starts_with(['(', ';', '%', '[']) || first.starts_with(['G', 'M', 'X', 'Y', 'Z', 'F', 'S', 'T', 'I', 'J']) && first[1..].trim_start().starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.') {
            code += 1;
        }
        if ["G0", "G1", "G00", "G01"].iter().any(|g| first.starts_with(g) && !first[g.len()..].starts_with(|c: char| c.is_ascii_digit())) {
            moves += 1;
        }
    }
    moves >= 3 && code * 5 >= lines * 4
}

/// Decodes a picture the way `image` does, plus TIFFs it refuses: scanners write 16-bit grey + alpha ("Multiband",
/// error log 2026-11-07). Those are read with the tiff crate: 1–2 samples a pixel = grey, 3+ = the first three as RGB.
pub fn picture(bytes: &[u8]) -> image::ImageResult<image::DynamicImage> {
    image::load_from_memory(bytes).or_else(|e| tiff_fallback(bytes).ok_or(e))
}

fn tiff_fallback(bytes: &[u8]) -> Option<image::DynamicImage> {
    use tiff::decoder::{Decoder, DecodingResult};
    let mut d = Decoder::new(std::io::Cursor::new(bytes)).ok()?;
    let (w, h) = d.dimensions().ok()?;
    let px = (w as usize).checked_mul(h as usize).filter(|&n| n > 0)?;
    // samples stored plane after plane would read as scrambled pixels: refused; grey stored white = 0 is flipped below
    if d.get_tag_u32(tiff::tags::Tag::PlanarConfiguration).is_ok_and(|p| p == 2) {
        return None;
    }
    let white_is_zero = d.get_tag_u32(tiff::tags::Tag::PhotometricInterpretation).is_ok_and(|p| p == 0);
    let v: Vec<u8> = match d.read_image().ok()? {
        DecodingResult::U8(v) => v,
        DecodingResult::U16(v) => v.iter().map(|&x| (x >> 8) as u8).collect(),
        _ => return None,
    };
    let n = v.len() / px;
    if n == 0 || v.len() != n * px {
        return None;
    }
    if n < 3 {
        image::GrayImage::from_raw(w, h, v.chunks(n).map(|c| if white_is_zero { 255 - c[0] } else { c[0] }).collect()).map(image::DynamicImage::ImageLuma8)
    } else {
        image::RgbImage::from_raw(w, h, v.chunks(n).flat_map(|c| [c[0], c[1], c[2]]).collect()).map(image::DynamicImage::ImageRgb8)
    }
}

/// .tlp and VCarve .crv replace the document; .svg / .dxf / .pdf / .ai add to it (layers from the file).
pub fn load(doc: &mut Document, name: &str, bytes: &[u8]) -> Loaded {
    // a browser tab has a few GB at most, and the importers copy the text: refuse the absurd before reading it
    if bytes.len() > MAX_IMPORT_BYTES {
        return Loaded::Error(crate::i18n::tf("That file is {mb} MB; GCarve opens files up to {max} MB. A drawing this big is usually full of pictures or far too many points: simplify it in the program that made it.", &[("mb", &(bytes.len() >> 20)), ("max", &(MAX_IMPORT_BYTES >> 20))]));
    }
    let mut ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if let Some(kind) = archive_kind(&ext, bytes) {
        return Loaded::Error(format!("{NO_ARCHIVES} This looks like a {kind} file: unpack it first and open the drawing inside (.svg, .dxf, .tlp ...)."));
    }
    let dwg;
    let text = if ext == "dwg" {
        dwg = match dwg_to_dxf(bytes) {
            Ok(t) => t,
            Err(e) => return Loaded::Error(e),
        };
        ext = "dxf".into();
        std::borrow::Cow::Borrowed(dwg.as_str())
    } else {
        text_of(bytes)
    };
    match ext.as_str() {
        "tlp" => match project::load_project(&text) {
            Ok(d) => Loaded::Project(Box::new(d), String::new()),
            Err(e) => Loaded::Error(e),
        },
        // a job template (VCarve .crvt): a project that always opens as a new one, so it is never saved over
        // a cut list: parts as labelled rectangles above the board; the app nests them onto sheets (cutlist.rs)
        "csv" => match crate::cutlist::parse(doc, &text) {
            Ok(parts) => {
                let n = crate::cutlist::add(doc, &parts).len();
                Loaded::Imported(n, format!("cut list: {} parts", parts.iter().map(|p| p.qty).sum::<usize>()))
            }
            Err(e) => Loaded::Error(crate::i18n::tf("Cut list: {e}", &[("e", &e)])),
        },
        "tlpt" => match project::load_project(&text) {
            Ok(d) => Loaded::Project(Box::new(d), i18n::t("a job template, opened as a new project (Save asks where it goes)").into()),
            Err(e) => Loaded::Error(e),
        },
        "crv" => match gcarve_core::crv::import_crv(bytes) {
            Ok((d, note)) => Loaded::Project(Box::new(d), note),
            Err(e) => Loaded::Error(e),
        },
        "c2d" => match gcarve_core::c2d::import_c2d(bytes) {
            Ok((mut d, note, texts)) => {
                c2d_texts(&mut d, &texts);
                Loaded::Project(Box::new(d), note)
            }
            Err(e) => Loaded::Error(e),
        },
        "svg" | "dxf" | "pdf" | "ai" | "eps" | "lbrn2" | "plt" | "hpgl" => {
            let mut r = match ext.as_str() {
                "svg" => svg::import_svg_with_text(&text),
                "dxf" => dxf::import_dxf_with_text(&text),
                "eps" => gcarve_core::pdf::import_eps(bytes),
                "lbrn2" => gcarve_core::lbrn::import_lbrn(&text),
                "plt" | "hpgl" => gcarve_core::hpgl::import_hpgl(&text),
                _ => gcarve_core::pdf::import_pdf(bytes), // .ai files carry a PDF copy of the artwork
            };
            if ext != name.rsplit('.').next().unwrap_or("").to_ascii_lowercase() {
                r.note = r.note.replacen("DXF", "DWG", 1); // read through its DXF form
            }
            if r.contours.is_empty() && r.texts.is_empty() {
                // an SVG that only wraps a picture (error log 2026-11-29): say what to do with it
                if ext == "svg" && r.note.contains("use/image") {
                    return Loaded::Error(crate::i18n::t("This SVG holds only a picture, no lines to cut. Open the picture itself and use Vectors › Create › Trace Image…, or put it under the drawing with View › Picture to Draw Over….").to_string());
                }
                // a 3D model saved as DXF / DWG (error log 2026-12: 5,184 3DFACE and no drawing): it comes in as a model
                if ext == "dxf" && r.note.contains("3DFACE") {
                    return Loaded::Model;
                }
                return Loaded::Error(crate::i18n::tf("Nothing to import. {note}", &[("note", &r.note)]));
            }
            doc.checkpoint();
            let n = r.contours.len();
            for (c, layer) in r.contours.into_iter().zip(r.layers) {
                let l = doc.layer_named(&layer);
                doc.add(c, Some(l));
            }
            let placed = crate::text::import_texts(doc, &r.texts);
            if placed > 0 {
                r.note += &format!("; {placed} text kept editable (double-click to change it or its font)");
            }
            Loaded::Imported(n, r.note)
        }
        "gsk" => match import_gsk(doc, &text) {
            Ok((n, note)) => Loaded::Imported(n, note),
            Err(e) => Loaded::Error(e),
        },
        e if GCODE_EXTS.contains(&e) => Loaded::Gcode(text.into_owned()),
        // controllers and forum posts save G-code as .txt too
        "txt" if gcode_like(&text) => Loaded::Gcode(text.into_owned()),
        "txt" => Loaded::Error(crate::i18n::t("This text file isn't G-code. GCarve opens G-code saved as .txt, and cut lists as .csv (name, width, height, count).").into()),
        e if IMAGE_EXTS.contains(&e) => Loaded::Image,
        "step" | "stp" | "sldprt" | "sldasm" | "iges" | "igs" | "f3d" | "ipt" | "3dm" => Loaded::Error(format!(
            "GCarve can't read .{ext} (3D CAD) files. In your CAD program export the outline you want to cut as DXF, DWG or SVG (or the shape as STL) and open that."
        )),
        _ => Loaded::Error(crate::i18n::tf("GCarve can't open .{ext} files. It opens GCarve projects (.tlp) and job templates (.tlpt), VCarve projects (.crv), Carbide Create projects (.c2d), SVG, DXF, AutoCAD DWG, PDF, Illustrator (.ai) and EPS, HPGL plot files (.plt), LightBurn (.lbrn2), 3D models (.stl .3mf .obj), G-code (.tap .nc .gcode) and pictures (PNG, JPEG, WebP, TIFF) to trace.", &[("ext", &ext)])),
    }
}

/// A GSketch model (.gsk): the flat panels GSketch writes into every save (outline + holes in inches, laid out
/// apart, with the stock thickness) come in as closed vectors, one layer per thickness ("0.75in"). The 3D model
/// itself stays GSketch's. Returns (vectors added, note).
pub fn import_gsk(doc: &mut Document, text: &str) -> Result<(usize, String), String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|_| i18n::t("That .gsk file is damaged.").to_string())?;
    if v.get("app").and_then(|a| a.as_str()) != Some(i18n::t("GSketch")) {
        return Err(i18n::t("That isn't a GSketch model.").into());
    }
    let panels = v.get("panels").and_then(|p| p.as_array()).filter(|p| !p.is_empty()).ok_or(i18n::t("This GSketch model has no flat panels to cut (or it was saved by an older GSketch: open it there and save it again)."))?;
    let pts = |l: &serde_json::Value| -> Option<Vec<gcarve_core::geom::Pt>> {
        let a = l.as_array()?;
        let out: Option<Vec<_>> = a.iter().map(|q| Some(gcarve_core::geom::pt(q.get(0)?.as_f64()?, q.get(1)?.as_f64()?))).collect();
        out.filter(|o| o.len() >= 3 && o.iter().all(|p| p.x.is_finite() && p.y.is_finite()))
    };
    doc.checkpoint();
    let mut n = 0;
    for p in panels {
        let t = p.get("thickness").and_then(|t| t.as_f64()).unwrap_or(0.0);
        let layer = doc.layer_named(&format!("{}in", format!("{t:.4}").trim_end_matches('0').trim_end_matches('.')));
        for l in std::iter::once(p.get("outline")).chain(p.get("holes").and_then(|h| h.as_array()).into_iter().flatten().map(Some)).flatten() {
            if let Some(q) = pts(l) {
                doc.add(gcarve_core::geom::make_polyline(&q, true), Some(layer));
                n += 1;
            }
        }
    }
    Ok((n, format!("{} panels from GSketch, one layer per stock thickness", panels.len())))
}

/// A .zip holding `files` as they are (stored, not compressed: G-code is small and every unzip tool reads it).
/// The web export hands over one download instead of one per file.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub fn zip(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    let le16 = |v: usize| (v as u16).to_le_bytes();
    let le32 = |v: usize| (v as u32).to_le_bytes();
    for (name, data) in files {
        let crc = crc32fast::hash(data);
        let offset = out.len();
        // shared part of the local and the central header: version 2.0, UTF-8 names, stored, 1980-01-01, crc, sizes, name length
        let mut head: Vec<u8> = Vec::new();
        head.extend(le16(20));
        head.extend(le16(0x0800));
        head.extend(le16(0));
        head.extend(le16(0));
        head.extend(le16(0x0021));
        head.extend(crc.to_le_bytes());
        head.extend(le32(data.len()));
        head.extend(le32(data.len()));
        head.extend(le16(name.len()));
        head.extend(le16(0));
        out.extend(0x0403_4b50u32.to_le_bytes());
        out.extend(&head);
        out.extend(name.as_bytes());
        out.extend(data);
        central.extend(0x0201_4b50u32.to_le_bytes());
        central.extend(le16(20));
        central.extend(&head);
        central.extend([0u8; 10]); // comment length (2), disk (2), internal (2) + external (4) attributes
        central.extend(le32(offset));
        central.extend(name.as_bytes());
    }
    let dir = out.len();
    out.extend(&central);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend(le16(files.len()));
    out.extend(le16(files.len()));
    out.extend(le32(central.len()));
    out.extend(le32(dir));
    out.extend(le16(0));
    out
}

#[cfg(test)]
mod zip_tests {
    /// `unzip` reads it back byte for byte (skipped where there is no unzip)
    #[test]
    fn zip_is_read_by_unzip() {
        let files = vec![("a_01_End_Mill.tap".to_string(), b"G0 X0 Y0\nM5\n".to_vec()), ("sheet_setup.html".to_string(), vec![b'x'; 70_000])];
        let z = super::zip(&files);
        let dir = std::env::temp_dir().join(format!("gcarve-zip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.zip");
        std::fs::write(&path, &z).unwrap();
        let Ok(out) = std::process::Command::new("unzip").arg("-o").arg(&path).arg("-d").arg(&dir).output() else { return };
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read(dir.join("a_01_End_Mill.tap")).unwrap(), files[0].1);
        assert_eq!(std::fs::read(dir.join("sheet_setup.html")).unwrap().len(), 70_000);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod scrub_tests {
    #[test]
    fn file_names_are_taken_out_of_reported_messages() {
        assert_eq!(super::scrub("Customer Smith sign.pdf: Nothing to import.", "Customer Smith sign.pdf"), "file.pdf: Nothing to import.");
        assert_eq!(super::scrub("Cannot save /Users/jo/Jobs/kitchen.tlp: denied", "/Users/jo/Jobs/kitchen.tlp"), "Cannot save file.tlp: denied");
        assert_eq!(super::scrub("Cannot save C:\\Jobs\\kitchen.tlp: denied", "kitchen.tlp"), "Cannot save C:\\Jobs\\file.tlp: denied");
    }
}

#[cfg(test)]
mod dwg_tests {
    /// a DXF made into a DWG (acadrust's writer) opens with the same shapes; real files: GCARVE_DWG=a.dwg
    #[test]
    fn dwg_opens_like_its_dxf() {
        let dxf = "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1018\n9\n$INSUNITS\n70\n1\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n\
0\nLINE\n8\nCuts\n10\n0\n20\n0\n30\n0\n11\n4\n21\n2\n31\n0\n0\nCIRCLE\n8\nHoles\n10\n2\n20\n1\n30\n0\n40\n0.5\n0\nENDSEC\n0\nEOF\n";
        let doc = acadrust::DxfReader::from_reader(std::io::Cursor::new(dxf.as_bytes().to_vec())).and_then(|r| r.read()).expect("dxf");
        let dwg = acadrust::DwgWriter::write_to_vec(&doc).expect("dwg");
        let mut d = gcarve_core::document::Document::default();
        match super::load(&mut d, "part.DWG", &dwg) {
            super::Loaded::Imported(n, _) => assert_eq!(n, 2),
            super::Loaded::Error(e) => panic!("{e}"),
            _ => panic!("not imported"),
        }
        let back = super::dxf_to_dwg(&gcarve_core::dxf::export_dxf(&[(&gcarve_core::geom::make_rect(0.0, 0.0, 3.0, 2.0), "Cuts")])).expect("export");
        let mut d = gcarve_core::document::Document::default();
        assert!(matches!(super::load(&mut d, "out.dwg", &back), super::Loaded::Imported(1, _)));
        let mut d = gcarve_core::document::Document::default();
        assert!(matches!(super::load(&mut d, "x.dwg", b"AC1032 not really"), super::Loaded::Error(_)));
        if let Ok(p) = std::env::var("GCARVE_DWG_FUZZ") { // damaged copies of a real DWG: no hang, no abort
            let good = std::fs::read(&p).expect("read");
            let mut seed = 0x9E37_79B9_7F4A_7C15u64;
            let mut rnd = move || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed };
            let worst = (0..300).map(|_| { // set GCARVE_EXE=target/release/gcarve: a damaged file must come back as an error
                let mut b = good.clone();
                for _ in 0..1 + rnd() % 40 { let at = (rnd() % b.len() as u64) as usize; b[at] = rnd() as u8; }
                if rnd() % 4 == 0 { b.truncate((rnd() % b.len() as u64) as usize); }
                let t = std::time::Instant::now();
                let mut d = gcarve_core::document::Document::default();
                let _ = super::load(&mut d, "x.dwg", &b);
                t.elapsed().as_millis()
            }).max().unwrap_or(0);
            println!("dwg fuzz: slowest damaged file {worst} ms");
        }
        if let Ok(dir) = std::env::var("GCARVE_CAD_DIR") { // survey: every .dxf / .dwg under a folder
            fn walk(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
                for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                    let p = e.path();
                    if p.is_dir() { walk(&p, out) } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dxf") || x.eq_ignore_ascii_case("dwg")) { out.push(p) }
                }
            }
            let mut all = Vec::new();
            walk(std::path::Path::new(&dir), &mut all);
            let (mut ok, mut bad) = (0, 0);
            for p in all {
                let Ok(b) = std::fs::read(&p) else { continue };
                let mut d = gcarve_core::document::Document::default();
                let t = std::time::Instant::now();
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| super::load(&mut d, &p.to_string_lossy(), &b))) {
                    Ok(super::Loaded::Imported(n, note)) => { ok += 1; println!("OK   {n:5} {:5}ms {} {note}", t.elapsed().as_millis(), p.display()) }
                    Ok(super::Loaded::Error(e)) => { bad += 1; println!("FAIL {} {e}", p.display()) }
                    Ok(_) => {}
                    Err(_) => { bad += 1; println!("PANIC {}", p.display()) }
                }
            }
            println!("survey: {ok} opened, {bad} failed");
        }
        if let Ok(p) = std::env::var("GCARVE_DWG") {
            let mut d = gcarve_core::document::Document::default();
            match super::load(&mut d, &p, &std::fs::read(&p).expect("read")) {
                super::Loaded::Imported(n, note) => println!("{p}: {n} shapes, layers {:?}; {note}", d.layers.iter().map(|l| &l.name).collect::<Vec<_>>()),
                super::Loaded::Error(e) => panic!("{p}: {e}"),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod gsk_tests {
    use super::*;

    #[test]
    fn a_gsketch_model_opens_as_vectors_by_thickness() {
        // what GSketch writes: two 3/4 panels (one with a hole) and a 1/4 back, laid out apart
        let gsk = r#"{"app":"GSketch","version":2,"mesh":{"verts":[],"faces":[]},
            "panels":[{"name":"Side","thickness":0.75,"outline":[[0,0],[24,0],[24,12],[0,12]],"holes":[[[4,4],[6,4],[6,6],[4,6]]]},
                      {"name":"Side","thickness":0.75,"outline":[[25,0],[49,0],[49,12],[25,12]],"holes":[]},
                      {"name":"Back","thickness":0.25,"outline":[[0,13],[30,13],[30,43],[0,43]],"holes":[]}]}"#;
        let mut doc = Document::default();
        match load(&mut doc, "cabinet.gsk", gsk.as_bytes()) {
            Loaded::Imported(n, note) => assert!(n == 4 && note.contains("3 panels"), "{n} {note}"),
            _ => panic!("not imported"),
        }
        let layer = |name: &str| doc.layers.iter().position(|l| l.name == name).map(|i| i as i32);
        let (thick, thin) = (layer("0.75in").expect("0.75in layer"), layer("0.25in").expect("0.25in layer"));
        assert_eq!(doc.shapes.iter().filter(|s| s.layer == thick).count(), 3);
        assert_eq!(doc.shapes.iter().filter(|s| s.layer == thin).count(), 1);
        assert!(doc.shapes.iter().all(|s| s.c.closed));
        // not a GSketch file, or one without panels: a plain refusal
        assert!(matches!(load(&mut Document::default(), "x.gsk", br#"{"app":"Other"}"#), Loaded::Error(_)));
        assert!(matches!(load(&mut Document::default(), "x.gsk", br#"{"app":"GSketch","mesh":{}}"#), Loaded::Error(_)));
        assert!(matches!(load(&mut Document::default(), "x.gsk", b"\xff\xfe junk"), Loaded::Error(_)));
    }

    #[test]
    fn a_plot_file_opens_one_layer_per_pen() {
        // pen 1: a 1 x 1 in square (40 units a mm), pen 2: an open line; .PLT in capitals like CorelDRAW writes it
        let plt = b"IN;SP1;PU0,0;PD1016,0,1016,1016,0,1016,0,0;SP2;PU2032,0;PD3048,0;";
        let mut doc = Document::default();
        assert!(matches!(load(&mut doc, "SIGN.PLT", plt), Loaded::Imported(2, _)));
        let layer = |name: &str| doc.layers.iter().position(|l| l.name == name).map(|i| i as i32).expect(name);
        let (p1, p2) = (layer("Pen 1"), layer("Pen 2"));
        let sq = doc.shapes.iter().find(|s| s.layer == p1).expect("square");
        let r = gcarve_core::geom::bounds(&sq.c);
        assert!(sq.c.closed && (r.w() - 1.0).abs() < 1e-6 && (r.h() - 1.0).abs() < 1e-6);
        assert!(doc.shapes.iter().any(|s| s.layer == p2 && !s.c.closed));
        assert!(OPEN_EXTS.contains(&"plt") && IMPORT_EXTS.contains(&"hpgl"));
    }

    #[test]
    fn a_carbide_create_project_opens_with_its_text_carved() {
        let json = r#"{"DOCUMENT_VALUES": {"WIDTH": 203.2, "HEIGHT": 101.6, "THICKNESS": 12.7, "RETRACT": 5},
          "RECT_OBJECTS": [{"id": "r", "position": [101.6, 50.8], "width": 190.5, "height": 88.9, "rotation": 0}], "CIRCLE_OBJECTS": [], "CURVE_OBJECTS": [], "REGULAR_POLYGON_OBJECTS": [],
          "TEXT_OBJECTS": [{"id": "t", "text": "OAK", "font": "Futura", "position": [50.8, 25.4], "width": 101.6, "rotation": 0}],
          "TOOLPATH_OBJECTS": [{"name": "Letters", "ofset_dir": 3, "enabled": true, "end_depth": -5, "stepdown": 2, "stepover": 1, "speeds": {"feedrate": 1000, "plungerate": 300, "rpm": 18000}, "tool": {"diameter": 12.7, "angle": 60, "corner_radius": 0, "flutes": 2, "name": "60 V"}, "elements": [{"uuid": "t"}], "uuid": "a"}]}"#;
        let mut doc = Document::default();
        match load(&mut doc, "plaque.c2d", json.as_bytes()) {
            Loaded::Project(d, note) => {
                assert!(note.starts_with("Carbide Create"), "{note}");
                assert_eq!(d.texts.len(), 1);
                let letters: Vec<_> = d.shapes.iter().filter(|s| s.text == d.texts[0].id).collect();
                assert!(letters.len() >= 3, "O, A, K and the O's hole");
                let mut b = gcarve_core::geom::Rect::default();
                letters.iter().for_each(|s| b.add_rect(&gcarve_core::geom::bounds(&s.c)));
                assert!((b.x0 - 2.0).abs() < 1e-6 && (b.y0 - 1.0).abs() < 1e-6 && (b.w() - 4.0).abs() < 1e-6, "as wide as Carbide Create laid it out: {b:?}");
                let op = &d.ops[0];
                assert!(op.shape_ids.len() == letters.len() && op.shape_ids.iter().all(|id| letters.iter().any(|s| s.id == *id)), "the V-carve got the letters");
                let gen = gcarve_core::pipeline::regenerate(&d);
                assert!(gen.warnings.is_empty() && !gen.paths[0].is_empty(), "{:?}", gen.warnings);
            }
            _ => panic!("not opened"),
        }
    }

    /// pictures of real ones: GCARVE_C2D_DIR=folder GCARVE_C2D_OUT=folder cargo test -p gcarve-app c2d_pictures -- --ignored
    #[test]
    #[ignore]
    fn c2d_pictures() {
        let (Ok(dir), Ok(out)) = (std::env::var("GCARVE_C2D_DIR"), std::env::var("GCARVE_C2D_OUT")) else { return };
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let mut doc = Document::default();
            if let Loaded::Project(d, note) = load(&mut doc, &name, &std::fs::read(e.path()).unwrap()) {
                let gen = gcarve_core::pipeline::regenerate(&d);
                println!("{name}: {note}; warnings {:?}", gen.warnings);
                if let Some((rgba, w, h, _)) = crate::setupsheet::carved(&d, &gen, 300_000) {
                    image::RgbaImage::from_raw(w, h, rgba).unwrap().save(format!("{out}/{name}.png")).unwrap();
                }
            }
        }
    }

    #[test]
    fn a_job_template_opens_as_a_new_project() {
        let mut src = Document::default();
        src.material.w = 24.0;
        src.add(gcarve_core::geom::make_rect(1.0, 1.0, 2.0, 2.0), None);
        let text = gcarve_core::project::save_project(&src);
        let mut doc = Document::default();
        // the note marks it as not a plain .tlp, so the app opens it unsaved with no path (never saved over)
        match load(&mut doc, "sign.tlpt", text.as_bytes()) {
            Loaded::Project(d, note) => assert!(d.material.w == 24.0 && d.shapes.len() == 1 && note.contains("job template")),
            _ => panic!("not opened as a project"),
        }
    }
}

#[cfg(test)]
mod archive_tests {
    use super::*;

    #[test]
    fn g_code_saved_as_txt_opens_and_other_text_does_not() {
        let mut doc = Document::default();
        let g = "(cut)\n%\nG20 G90\nM3 S18000\nG0 Z0.2\nG0X1Y1\nN10 G1 Z-0.1 F30\nG01 X2 Y1 F60\nX2 Y2\nG02 X1 Y2 I-0.5 J0\nM5\nM30\n";
        assert!(matches!(load(&mut doc, "job.TXT", g.as_bytes()), Loaded::Gcode(_)));
        let notes = "Gift for Grandma\nX marks the spot\nGo to the shop at 3\nG0 is a rapid\n";
        assert!(matches!(load(&mut doc, "notes.txt", notes.as_bytes()), Loaded::Error(_)));
        assert!(matches!(load(&mut doc, "scan.tiff", b"II*\0"), Loaded::Image));
        let mut tif = Vec::new();
        image::RgbaImage::from_pixel(4, 3, image::Rgba([9, 9, 9, 255])).write_to(&mut std::io::Cursor::new(&mut tif), image::ImageFormat::Tiff).unwrap();
        assert_eq!(image::load_from_memory(&tif).unwrap().width(), 4, "TIFF pictures decode for tracing");
        // 16-bit grey + alpha, which image refuses ("Unhandled TIFF color type Multiband")
        struct GrayA16;
        impl tiff::encoder::colortype::ColorType for GrayA16 {
            type Inner = u16;
            const TIFF_VALUE: tiff::tags::PhotometricInterpretation = tiff::tags::PhotometricInterpretation::BlackIsZero;
            const BITS_PER_SAMPLE: &'static [u16] = &[16, 16];
            const SAMPLE_FORMAT: &'static [tiff::tags::SampleFormat] = &[tiff::tags::SampleFormat::Uint; 2];
            fn horizontal_predict(row: &[u16], result: &mut Vec<u16>) {
                result.extend_from_slice(row);
            }
        }
        let mut tif = std::io::Cursor::new(Vec::new());
        let px: Vec<u16> = (0..12).flat_map(|i| [i * 5000, 65535]).collect();
        tiff::encoder::TiffEncoder::new(&mut tif).unwrap().write_image::<GrayA16>(4, 3, &px).unwrap();
        assert!(image::load_from_memory(tif.get_ref()).is_err(), "image still refuses it: the fallback is needed");
        let g = picture(tif.get_ref()).unwrap().to_luma8();
        assert_eq!((g.width(), g.height(), g.get_pixel(2, 0)[0]), (4, 3, (10000u16 >> 8) as u8));
    }

    #[test]
    fn archives_are_refused_whatever_they_are_called_but_a_3mf_passes() {
        let mut doc = Document::default();
        for (name, bytes) in [("job.zip", &b"anything"[..]), ("drawing.svg", b"PK\x03\x04...."), ("a.dxf", &[0x1f, 0x8b, 8, 0]), ("x.rar", b"Rar!\x1a\x07\x00"), ("model.7z", b"")] {
            match load(&mut doc, name, bytes) {
                Loaded::Error(e) => assert!(e.starts_with(NO_ARCHIVES), "{name}: {e}"),
                _ => panic!("{name} was not refused"),
            }
        }
        assert_eq!(archive_kind("3mf", b"PK\x03\x04"), None);
    }
}

#[cfg(test)]
mod bom_tests {
    /// a bit library saved by a Windows editor (byte-order mark first) imports like any other
    #[test]
    fn a_byte_order_mark_is_dropped_before_reading() {
        let lib = br#"{"tools":[{"name":"1/4 End Mill","type":"endmill","diameter":0.25}]}"#;
        let with_bom = [&[0xEF, 0xBB, 0xBF][..], lib].concat();
        assert!(crate::toollib::import(&String::from_utf8_lossy(&with_bom)).is_err(), "the reader alone trips on it");
        let tools = crate::toollib::import(&String::from_utf8_lossy(&super::without_bom(with_bom))).unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(super::without_bom(lib.to_vec()), lib.to_vec(), "files without one are untouched");
    }
}

#[cfg(test)]
mod picture_svg_tests {
    /// an SVG that only wraps a picture says what to do with it (error log 2026-11-29)
    #[test]
    fn an_svg_holding_only_a_picture_says_how_to_use_it() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><image href="data:image/png;base64,AAAA" width="100" height="100"/></svg>"#;
        let mut d = gcarve_core::document::Document::default();
        match super::load(&mut d, "logo.svg", svg) {
            super::Loaded::Error(e) => assert!(e.contains("only a picture"), "{e}"),
            _ => panic!("expected an error"),
        }
    }
}

#[cfg(test)]
mod error_log_2026_12_tests {
    use super::{load, model_tris, Loaded};
    use gcarve_core::document::Document;

    /// an SVG saved as UTF-16 (byte-order mark or not) reads like its UTF-8 twin; it used to be "Nothing to import"
    #[test]
    fn a_utf16_svg_opens() {
        let svg = "<svg width=\"100\" height=\"100\"><path d=\"M0 0 L10 0 L10 10 Z\"/></svg>";
        let le: Vec<u8> = svg.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be_bom: Vec<u8> = [0xfe, 0xff].into_iter().chain(svg.encode_utf16().flat_map(u16::to_be_bytes)).collect();
        for bytes in [le, be_bom, svg.as_bytes().to_vec()] {
            assert!(matches!(load(&mut Document::default(), "a.svg", &bytes), Loaded::Imported(1, _)));
        }
    }

    /// a DXF holding only 3D faces is a 3D model: the app is told so, and the model loader reads its triangles
    #[test]
    fn a_dxf_of_3d_faces_comes_in_as_a_model() {
        let dxf = "0\nSECTION\n2\nENTITIES\n0\n3DFACE\n10\n0\n20\n0\n30\n0\n11\n4\n21\n0\n31\n0\n12\n4\n22\n3\n32\n1\n13\n0\n23\n3\n33\n1\n0\nENDSEC\n0\nEOF\n";
        assert!(matches!(load(&mut Document::default(), "part.DXF", dxf.as_bytes()), Loaded::Model));
        assert_eq!(model_tris("part.DXF", dxf.as_bytes()).unwrap().len(), 2);
        assert!(model_tris("flat.dxf", b"0\nSECTION\n2\nENTITIES\n0\nENDSEC\n0\nEOF\n").is_err());
    }
}
