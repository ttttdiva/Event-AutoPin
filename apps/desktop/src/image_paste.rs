//! 画像セル用の貼り付け。変更前の参照だけを一段保持し、取り消しても画像は消さない。
use crate::{app::EventAutoPinApp, state::ActiveTab};
use anyhow::{Context as _, Result, ensure};
use gpui::{ClipboardEntry, Context, KeyDownEvent, Window};
use serde_json::{Value, json};
use std::{
    io::{Cursor, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, PartialEq)]
struct Cell {
    event: PathBuf,
    row: usize,
    name: String,
    space: String,
    catalog: bool,
}

impl Cell {
    fn key(&self) -> &'static str {
        if self.catalog {
            "item_images"
        } else {
            "circle_cut_filename"
        }
    }

    fn current(&self, app: &EventAutoPinApp) -> bool {
        app.state.current_event.as_ref().is_some_and(|ev| {
            ev.entry.dir == self.event
                && ev
                    .document
                    .circles()
                    .get(self.row)
                    .is_some_and(|c| c.name() == self.name && c.space() == self.space)
        })
    }
}

struct Undo {
    cell: Cell,
    before: Option<Value>,
    after: Value,
}

#[derive(Default)]
pub struct ImagePaste {
    selected: Option<Cell>,
    undo: Option<Undo>,
    pending: Option<gpui::Task<()>>,
}

pub fn select(
    app: &mut EventAutoPinApp,
    row: usize,
    catalog: bool,
    window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) {
    let Some(ev) = app.state.current_event.as_ref() else {
        return;
    };
    let Some(circle) = ev.document.circles().get(row) else {
        return;
    };
    app.image_paste.selected = Some(Cell {
        event: ev.entry.dir.clone(),
        row,
        name: circle.name().to_owned(),
        space: circle.space().to_owned(),
        catalog,
    });

    window.focus(&app.focus_handle, cx);
}

pub fn handle_key(
    app: &mut EventAutoPinApp,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) {
    let m = event.keystroke.modifiers;
    if !m.control
        || m.alt
        || m.shift
        || event.is_held
        || app.state.active_tab != ActiveTab::Circles
        || app.state.viewer.is_some()
        || !app.focus_handle.is_focused(window)
    {
        return;
    }
    match event.keystroke.key.as_str() {
        "z" => {
            let Some(undo) = app.image_paste.undo.take() else {
                return;
            };
            if !undo.cell.current(app) {
                return;
            }
            let Some(circle) = app
                .state
                .current_event
                .as_mut()
                .and_then(|ev| ev.document.circles_mut().get_mut(undo.cell.row))
            else {
                return;
            };
            let key = undo.cell.key();
            if circle.get(key) != Some(&undo.after) {
                return;
            }
            if let Some(value) = undo.before {
                circle.set(key, value);
            } else {
                circle.remove(key);
            }
            app.state.dirty = true;
            app.schedule_autosave(cx);
            cx.notify();
        }
        "v" => {
            let Some(cell) = app.image_paste.selected.clone().filter(|c| c.current(app)) else {
                return;
            };
            let Some(image) = cx.read_from_clipboard().and_then(|item| {
                item.into_entries().find_map(|entry| match entry {
                    ClipboardEntry::Image(image) => Some(image),
                    _ => None,
                })
            }) else {
                return;
            };
            replace(app, cell, Some(image.bytes), cx);
        }
        _ => return,
    }
    cx.stop_propagation();
}

pub fn pick(app: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) {
    if let Some(cell) = app.image_paste.selected.clone().filter(|c| c.current(app)) {
        replace(app, cell, None, cx);
    }
}

pub fn remove(app: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) {
    let Some(cell) = app.image_paste.selected.clone().filter(|c| c.current(app)) else {
        return;
    };
    let before = value(app, &cell);
    app.image_paste.pending = None;
    apply(app, cell, before, String::new(), cx);
}

fn value(app: &EventAutoPinApp, cell: &Cell) -> Option<Value> {
    app.state
        .current_event
        .as_ref()
        .and_then(|ev| ev.document.circles().get(cell.row))
        .and_then(|circle| circle.get(cell.key()))
        .cloned()
}

fn replace(
    app: &mut EventAutoPinApp,
    cell: Cell,
    bytes: Option<Vec<u8>>,
    cx: &mut Context<EventAutoPinApp>,
) {
    let before = value(app, &cell);
    let dir = cell.event.clone();
    let catalog = cell.catalog;
    let dialog = bytes.is_none().then(|| {
        cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("画像を選択".into()),
        })
    });
    app.image_paste.pending = Some(cx.spawn(async move |this, cx| {
        let file = if let Some(dialog) = dialog {
            let Ok(Ok(Some(paths))) = dialog.await else {
                return;
            };
            paths.into_iter().next()
        } else {
            None
        };
        let result = cx
            .background_executor()
            .spawn(async move {
                let data = match bytes {
                    Some(bytes) => bytes,
                    None => std::fs::read(file.context("画像が選択されていません")?)?,
                };
                store(&dir, catalog, &data)
            })
            .await;
        let _ = this.update(cx, |app, cx| {
            if !cell.current(app) {
                return;
            }
            match result {
                Ok(path) => apply(app, cell, before, path, cx),
                Err(err) => {
                    app.state.set_error(format!("画像保存失敗: {err}"));
                    cx.notify();
                }
            }
        });
    }));
}

fn apply(
    app: &mut EventAutoPinApp,
    cell: Cell,
    before: Option<Value>,
    path: String,
    cx: &mut Context<EventAutoPinApp>,
) {
    let Some(circle) = app
        .state
        .current_event
        .as_mut()
        .and_then(|ev| ev.document.circles_mut().get_mut(cell.row))
    else {
        return;
    };
    if circle.get(cell.key()) != before.as_ref() {
        return;
    }

    let removing = path.is_empty();
    let after = if removing && cell.catalog {
        json!([])
    } else if cell.catalog {
        json!([{"path":path,"source":"local"}])
    } else {
        Value::String(path)
    };
    circle.set(cell.key(), after.clone());
    app.state.dirty = true;
    if !removing && !cell.catalog && !cell.name.is_empty() {
        let previous = app.state.selected_circle_index.replace(cell.row);
        let registered = app.state.register_selected_default_cut();
        app.state.selected_circle_index = previous;
        if let Err(error) = registered {
            app.state
                .set_error(format!("標準カットの登録に失敗しました: {error}"));
        }
    }
    app.image_paste.undo = Some(Undo {
        cell,
        before,
        after,
    });
    app.schedule_autosave(cx);
    cx.notify();
}

fn store(root: &Path, catalog: bool, bytes: &[u8]) -> Result<String> {
    let sub = if catalog { "items" } else { "circles" };
    let dir = root.join(sub);
    std::fs::create_dir_all(&dir)?;
    ensure!(
        dir.canonicalize()?.parent() == Some(root.canonicalize()?.as_path()),
        "画像保存先がイベント外です"
    );
    let image = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()?
        .decode()?;
    let mut asset = tempfile::Builder::new()
        .prefix("paste_")
        .suffix(".png")
        .tempfile_in(dir)?;
    image.write_to(asset.as_file_mut(), image::ImageFormat::Png)?;
    asset.flush()?;
    let (_, path) = asset.keep()?;
    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("画像名が不正です")?;
    Ok(format!("{sub}/{filename}"))
}

pub fn pick_item(
    app: &mut EventAutoPinApp,
    row: usize,
    item: usize,
    cx: &mut Context<EventAutoPinApp>,
) {
    let Some(ev) = &app.state.current_event else {
        return;
    };
    let Some(circle) = ev.document.circles().get(row) else {
        return;
    };
    let Some(original) = circle.array("items").and_then(|a| a.get(item)).cloned() else {
        return;
    };
    let cell = Cell {
        event: ev.entry.dir.clone(),
        row,
        name: circle.name().to_owned(),
        space: circle.space().to_owned(),
        catalog: true,
    };
    let prompt = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("画像を選択".into()),
    });
    app.image_paste.pending = Some(cx.spawn(async move |this, cx| {
        let Ok(Ok(Some(paths))) = prompt.await else {
            return;
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        let dir = cell.event.clone();
        let result = cx
            .background_executor()
            .spawn(async move { store(&dir, true, &std::fs::read(path)?) })
            .await;
        let _ = this.update(cx, |app, cx| {
            if !cell.current(app) {
                return;
            }
            let Some(circle) = app
                .state
                .current_event
                .as_mut()
                .and_then(|ev| ev.document.circles_mut().get_mut(row))
            else {
                return;
            };
            let Some(mut items) = circle.array("items").cloned() else {
                return;
            };
            if items.get(item) != Some(&original) {
                return;
            }
            match result {
                Ok(path) => {
                    if let Some(name) = original.as_str() {
                        items[item] = json!({"name":name});
                    }
                    if let Some(obj) = items[item].as_object_mut() {
                        obj.insert("image".into(), json!(path));
                        circle.set("items", items);
                        app.state.dirty = true;
                        app.schedule_autosave(cx);
                    }
                }
                Err(err) => app.state.set_error(format!("画像保存失敗: {err}")),
            }
            cx.notify();
        });
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_bitmap_becomes_unique_event_png() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut data = Cursor::new(Vec::new());
        image::RgbImage::new(2, 3).write_to(&mut data, image::ImageFormat::Bmp)?;
        let cut = store(root.path(), false, data.get_ref())?;
        let page = store(root.path(), true, data.get_ref())?;
        assert!(cut.starts_with("circles/paste_"));
        assert!(page.starts_with("items/paste_"));
        assert_ne!(page, store(root.path(), true, data.get_ref())?);
        assert_eq!(image::image_dimensions(root.path().join(cut))?, (2, 3));
        assert!(store(root.path(), false, b"invalid").is_err());
        Ok(())
    }
}
