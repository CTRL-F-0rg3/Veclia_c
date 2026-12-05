mod engine;

use engine::{ConnectInfo, Engine};
use tauri::{AppHandle, Emitter, Manager, State};
use veclia_proto::ClientMsg;

#[tauri::command]
async fn connect(
    app: AppHandle,
    engine: State<'_, Engine>,
    target: String,
    proxy: Option<String>,
) -> Result<ConnectInfo, String> {
    engine
        .connect(target, proxy, move |v| {
            let _ = app.emit("veclia", v);
        })
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn send(engine: State<'_, Engine>, msg: serde_json::Value) -> Result<(), String> {
    let m: ClientMsg = serde_json::from_value(msg).map_err(|e| e.to_string())?;
    engine.send(m).map_err(|e| e.to_string())
}

#[tauri::command]
fn disconnect(engine: State<'_, Engine>) {
    engine.disconnect();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            app.manage(Engine::new(dir)?);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![connect, send, disconnect])
        .run(tauri::generate_context!())
        .expect("blad uruchamiania aplikacji Veclia");
}
