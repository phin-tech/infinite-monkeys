use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use tauri::Manager;

const LOCAL_LISTEN: &str = "127.0.0.1:8088";
const CONNECT_TIMEOUT: Duration = Duration::from_millis(150);
const READY_TIMEOUT: Duration = Duration::from_secs(3);

fn server_listening(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).is_ok()
}

fn ensure_local_server(app: &tauri::App) {
    let Ok(addr) = LOCAL_LISTEN.parse::<SocketAddr>() else {
        eprintln!("invalid embedded server address: {LOCAL_LISTEN}");
        return;
    };
    if server_listening(addr) {
        return;
    }

    let data_dir = match app.path().app_data_dir() {
        Ok(dir) => dir,
        Err(error) => {
            eprintln!("could not resolve app data directory: {error}");
            return;
        }
    };
    if let Err(error) = std::fs::create_dir_all(&data_dir) {
        eprintln!(
            "could not create app data directory {}: {error}",
            data_dir.display()
        );
        return;
    }
    let db_path = data_dir.join("monkeys.sqlite");
    std::thread::spawn(move || {
        if let Err(error) = infinite_monkeys::serve_local(&db_path, LOCAL_LISTEN) {
            eprintln!("embedded infinite-monkeys server exited: {error}");
        }
    });

    let deadline = Instant::now() + READY_TIMEOUT;
    while Instant::now() < deadline {
        if server_listening(addr) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            ensure_local_server(app);
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
