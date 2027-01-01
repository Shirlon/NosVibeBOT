//! The tools of the tool API: what the player answers one that asks to be allowed, and
//! taking back what one was allowed; and the pages tools show (docs/EMBEDDING.md). Which
//! tools there are, and which ask, is told to whoever subscribed. Only the window of
//! NosVibeBOT can call these: a tool cannot allow itself, and its page calls nothing.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::Context;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent, webview::NewWindowResponse};

use super::{Answer, Shared, on_tokio, said};

/// The label of the window the page of a tool's connection has to itself: never `main`,
/// which is the only window the app's commands answer (capabilities/default.json). A tool's
/// id has no `:`, so no tool's windows are taken for another's.
fn window_of(id: &str, connection: u64) -> String {
    format!("tool:{id}:{connection}")
}

/// Closes the windows of a tool's pages, but for the one labelled `keep`.
fn close_windows_of(app: &AppHandle, id: &str, keep: Option<&str>) {
    let prefix = format!("tool:{id}:");
    for (label, window) in app.webview_windows() {
        if label.starts_with(&prefix) && Some(label.as_str()) != keep {
            let _ = window.destroy();
        }
    }
}

/// Answers a tool that asks to be allowed; `request` is what it asked with.
#[tauri::command]
pub fn answer_tool(runtime: Shared<'_>, request: u64, allow: bool) -> Answer<()> {
    on_tokio(|| said(runtime.answer_tool(request, allow)))
}

/// Takes back what a tool was allowed: its connections may do nothing from now on, and
/// it asks again the next time.
#[tauri::command]
pub fn forget_tool(app: AppHandle, runtime: Shared<'_>, id: String) -> Answer<()> {
    let forgotten = on_tokio(|| said(runtime.forget_tool(&id)));
    // Whatever was kept on disk, its page is not shown any more.
    close_windows_of(&app, &id, None);
    forgotten
}

/// Where the page of a tool's connection is, for the window to put it in a frame: only
/// while that connection is the one whose page the tool shows, and the process that
/// registered it still serves it.
#[tauri::command]
pub async fn tool_page(runtime: Shared<'_>, id: String, connection: u64) -> Answer<String> {
    let (url, now) = said(runtime.tool_page(&id))?;
    if now != connection {
        return Err(format!("`{id}` connected again: its page is another one now"));
    }
    Ok(url)
}

/// Shows the page of a tool in a window of its own, which can do no more than the frame:
/// it calls none of the app's commands, stays on the tool's own server, and opens no
/// other window, and downloads nothing. Brought to the front if it is open already; closed
/// when the connection whose page it shows ends, or its process stops serving it.
#[tauri::command]
pub async fn open_tool_window(app: AppHandle, runtime: Shared<'_>, id: String) -> Answer<()> {
    let shown = runtime.tool_page(&id);
    let label = shown.as_ref().ok().map(|(_, connection)| window_of(&id, *connection));
    // One of another connection shows what is not the tool's page any more.
    close_windows_of(&app, &id, label.as_deref());
    let (page, connection) = said(shown)?;
    let label = window_of(&id, connection);
    if let Some(window) = app.get_webview_window(&label) {
        let _ = window.unminimize();
        return said(window.set_focus().context("cannot show the window of the tool"));
    }
    let name = runtime.tool_name(&id).unwrap_or_else(|| id.clone());
    let url: tauri::Url = said(page.parse().context("the page of the tool is not a URL"))?;
    let origin = url.origin();
    let built = WebviewWindowBuilder::new(&app, &label, WebviewUrl::External(url))
        // The title is NosVibeBOT's, not the page's: it says whose page this is.
        .title(format!("{name} (a tool, not part of NosVibeBOT)"))
        .inner_size(1000.0, 720.0)
        .on_navigation(move |to| to.origin() == origin)
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_download(|_, _| false)
        .build();
    let window = said(built.context("cannot open a window for the tool"))?;

    // Watches this window, and not one opened later under the same label.
    let gone = Arc::new(AtomicBool::new(false));
    window.on_window_event({
        let gone = gone.clone();
        move |event| {
            if matches!(event, WindowEvent::Destroyed) {
                gone.store(true, Ordering::Relaxed);
            }
        }
    });
    let runtime = runtime.inner().clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if gone.load(Ordering::Relaxed) {
                return;
            }
            if runtime.tool_page(&id).map(|(_, now)| now).ok() != Some(connection) {
                let _ = window.destroy();
                return;
            }
        }
    });
    Ok(())
}

const CCTV_WINDOW: &str = "cctv";

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CctvPreview {
    status: &'static str,
    width: u32,
    height: u32,
    data_url: Option<String>,
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((triple >> 6) & 0x3F) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3F) as usize] as char } else { '=' });
    }
    out
}

#[tauri::command]
pub async fn open_cctv_window(app: AppHandle) -> Answer<()> {
    if let Some(window) = app.get_webview_window(CCTV_WINDOW) {
        let _ = window.show();
        let _ = window.unminimize();
        return said(window.set_focus().context("cannot focus CCTV window"));
    }

    let url = WebviewUrl::App("index.html#cctv".into());
    let built = WebviewWindowBuilder::new(&app, CCTV_WINDOW, url)
        .title("NosVibeBOT — CCTV")
        .inner_size(1060.0, 680.0)
        .min_inner_size(480.0, 320.0)
        .resizable(true)
        .build();
    said(built.context("cannot open CCTV window").map(|_| ()))
}

#[tauri::command]
pub fn set_cctv_always_on_top(app: AppHandle, on: bool) -> Answer<()> {
    if let Some(window) = app.get_webview_window(CCTV_WINDOW) {
        said(window.set_always_on_top(on).context("cannot change CCTV always-on-top"))?;
    }
    Ok(())
}

#[tauri::command]
pub async fn capture_client_preview(runtime: Shared<'_>, client_id: String, max_width: Option<u32>) -> Answer<CctvPreview> {
    let Some(client) = runtime.clients().into_iter().find(|c| c.id == client_id) else {
        return Ok(CctvPreview { status: "not_found", width: 0, height: 0, data_url: None });
    };
    let pid = client.pid;
    let width = max_width.unwrap_or(480);
    let captured = said(
        tokio::task::spawn_blocking(move || nosvibebot_clients::capture_window_png(pid, width))
            .await
            .context("preview capture task failed")
            .and_then(|res| res),
    )?;
    let (status, data_url) = match captured.status {
        nosvibebot_clients::WindowPreviewStatus::Ok => ("ok", Some(format!("data:image/png;base64,{}", encode_base64(&captured.png)))),
        nosvibebot_clients::WindowPreviewStatus::Minimized => ("minimized", None),
        nosvibebot_clients::WindowPreviewStatus::NotFound => ("not_found", None),
    };
    Ok(CctvPreview { status, width: captured.width, height: captured.height, data_url })
}

#[tauri::command]
pub async fn capture_client_frame(runtime: Shared<'_>, client_id: String, max_width: Option<u32>) -> Answer<tauri::ipc::Response> {
    let Some(client) = runtime.clients().into_iter().find(|c| c.id == client_id) else {
        let missing = nosvibebot_clients::RawWindowFrame {
            status: nosvibebot_clients::WindowPreviewStatus::NotFound,
            width: 0,
            height: 0,
            rgba: Vec::new(),
        };
        return Ok(tauri::ipc::Response::new(nosvibebot_clients::encode_frame_packet(&missing)));
    };
    let pid = client.pid;
    let width = max_width.unwrap_or(480);
    let captured = said(
        tokio::task::spawn_blocking(move || nosvibebot_clients::capture_window_rgba(pid, width))
            .await
            .context("live frame capture task failed")
            .and_then(|res| res),
    )?;
    Ok(tauri::ipc::Response::new(nosvibebot_clients::encode_frame_packet(&captured)))
}

#[tauri::command]
pub async fn focus_client_window(runtime: Shared<'_>, client_id: String) -> Answer<()> {
    let Some(client) = runtime.clients().into_iter().find(|c| c.id == client_id) else {
        return Err("game client not found".into());
    };
    let pid = client.pid;
    said(
        tokio::task::spawn_blocking(move || nosvibebot_clients::focus_window(pid))
            .await
            .context("focus task failed")
            .and_then(|res| res)
            .map(|_| ()),
    )
}
