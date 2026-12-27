//! Arusin Drop — kirim file antar perangkat di jaringan lokal.
//!
//! Cara kerja (semua beneran, bukan mockup):
//! - Discovery: thread UDP broadcast `Announce` tiap 2 detik ke port
//!   47831 + dengar announce perangkat lain. Peer yang nggak terdengar
//!   >7 detik dianggap pergi. Balasan unicast dipakai biar dua arah
//!   ketemu walau broadcast cuma tembus satu arah.
//! - Transfer: server TCP di port 47832 (geser +1.. kalau dipakai).
//!   Header JSON satu baris, penerima WAJIB klik terima di UI sebelum
//!   byte file ditulis ke `Downloads/ArusinDrop`. Nama file disanitasi
//!   di `arusin-core` (anti path traversal), ukuran >50 GiB ditolak.
//! - Bluetooth v0.1: cuma scan/menemukan perangkat (Linux
//!   `bluetoothctl`, Windows PowerShell PnP). Transfer tetap WiFi/LAN,
//!   BLE advertise belum ada. Ditulis jujur di UI + README.
//!
//! Port bisa diganti lewat env `ARUSIN_DROP_UDP_PORT` /
//! `ARUSIN_DROP_TCP_PORT` (buat jalanin dua instance di satu mesin).

use arusin_core::{
    default_device_name, default_download_dir, local_ip, new_device_id, parse_announce,
    parse_bluetoothctl_devices, parse_windows_pnp_bluetooth, receive_file_over, sanitize_file_name,
    send_file_to, unique_path, Announce, BluetoothDevice, DISCOVERY_PORT, TRANSFER_PORT,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde::Serialize;
use std::collections::HashMap;
use std::io::Write as _;
use std::net::{IpAddr, TcpListener, UdpSocket};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};

struct Peer {
    name: String,
    ip: IpAddr,
    tcp_port: u16,
    last_seen: Instant,
}

struct Inner {
    id: String,
    name: Mutex<String>,
    peers: Mutex<HashMap<String, Peer>>,
    /// offer_id -> pengirim keputusan terima/tolak dari UI.
    pending: Mutex<HashMap<String, mpsc::Sender<bool>>>,
    /// upload_id -> (path singgah, ukuran diharapkan, byte tertulis).
    /// Buat file pilihan picker HP (input file WebView): JS ngirim
    /// potongan base64, Rust nulis ke folder singgah, baru file itu
    /// yang dikirim lewat TCP kayak file desktop biasa.
    uploads: Mutex<HashMap<String, (PathBuf, u64, u64)>>,
    tcp_port: u16,
    udp_port: u16,
    download_dir: PathBuf,
}

struct AppState {
    inner: Arc<Inner>,
}

fn env_port(key: &str, fallback: u16) -> u16 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|p| *p != 0)
        .unwrap_or(fallback)
}

// ---------------------------------------------------------------- payload UI

#[derive(Serialize, Clone)]
struct Info {
    id: String,
    name: String,
    ip: Option<String>,
    tcp_port: u16,
    udp_port: u16,
    download_dir: String,
    os: &'static str,
}

#[derive(Serialize, Clone)]
struct PeerView {
    id: String,
    name: String,
    ip: String,
    tcp_port: u16,
}

#[derive(Serialize, Clone)]
struct OfferView {
    offer_id: String,
    file_name: String,
    size: u64,
    sender_name: String,
    from_ip: String,
}

#[derive(Serialize, Clone)]
struct ProgressView {
    direction: &'static str, // "kirim" | "terima"
    file_name: String,
    done: u64,
    total: u64,
}

#[derive(Serialize, Clone)]
struct DoneView {
    direction: &'static str,
    file_name: String,
    detail: String,
}

// ---------------------------------------------------------------- command

#[tauri::command]
fn get_info(state: State<AppState>) -> Info {
    let inner = &state.inner;
    Info {
        id: inner.id.clone(),
        name: inner.name.lock().unwrap().clone(),
        ip: local_ip().map(|ip| ip.to_string()),
        tcp_port: inner.tcp_port,
        udp_port: inner.udp_port,
        download_dir: if cfg!(target_os = "android") {
            "Download/ArusinDrop".to_string()
        } else {
            inner.download_dir.display().to_string()
        },
        os: std::env::consts::OS,
    }
}

#[tauri::command]
fn set_name(state: State<AppState>, name: String) -> Result<String, String> {
    let name: String = name.trim().chars().take(48).collect();
    if name.is_empty() {
        return Err("nama nggak boleh kosong".into());
    }
    *state.inner.name.lock().unwrap() = name.clone();
    Ok(name)
}

#[tauri::command]
fn get_peers(state: State<AppState>) -> Vec<PeerView> {
    let mut peers = state.inner.peers.lock().unwrap();
    peers.retain(|_, p| p.last_seen.elapsed() <= Duration::from_secs(7));
    let mut out: Vec<PeerView> = peers
        .iter()
        .map(|(id, p)| PeerView {
            id: id.clone(),
            name: p.name.clone(),
            ip: p.ip.to_string(),
            tcp_port: p.tcp_port,
        })
        .collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// Mulai kirim file ke peer hasil discovery (`peer_id`) atau ke IP
/// manual (`ip` + `port`, buat kalau broadcast diblokir router).
/// Progres/selesai/gagal dikirim sebagai event ke UI.
#[tauri::command]
fn send_file(
    app: AppHandle,
    state: State<AppState>,
    path: String,
    peer_id: Option<String>,
    ip: Option<String>,
    port: Option<u16>,
) -> Result<String, String> {
    let file_path = PathBuf::from(path.trim());
    let meta = std::fs::metadata(&file_path)
        .map_err(|e| format!("file nggak ketemu/nggak bisa dibaca: {e}"))?;
    if !meta.is_file() {
        return Err("yang dipilih bukan file biasa (folder belum didukung)".into());
    }
    let (target_ip, target_port, target_name) = if let Some(pid) = peer_id {
        let peers = state.inner.peers.lock().unwrap();
        let peer = peers
            .get(&pid)
            .ok_or("perangkat itu udah nggak kelihatan, tunggu discovery lagi")?;
        (peer.ip, peer.tcp_port, peer.name.clone())
    } else if let Some(ip_str) = ip {
        let parsed: IpAddr = ip_str
            .trim()
            .parse()
            .map_err(|_| format!("IP '{ip_str}' nggak valid"))?;
        (parsed, port.unwrap_or(TRANSFER_PORT), ip_str)
    } else {
        return Err("pilih perangkat tujuan dulu".into());
    };

    let sender_name = state.inner.name.lock().unwrap().clone();
    let file_name = file_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let target_name_thread = target_name.clone();
    std::thread::spawn(move || {
        let target_name = target_name_thread;
        let app2 = app.clone();
        let name2 = file_name.clone();
        let mut progress = move |done: u64, total: u64| {
            let _ = app2.emit(
                "transfer-progress",
                ProgressView {
                    direction: "kirim",
                    file_name: name2.clone(),
                    done,
                    total,
                },
            );
        };
        match send_file_to(
            target_ip,
            target_port,
            &file_path,
            &sender_name,
            &mut progress,
        ) {
            Ok(()) => {
                let _ = app.emit(
                    "transfer-done",
                    DoneView {
                        direction: "kirim",
                        file_name,
                        detail: format!("terkirim ke {target_name}"),
                    },
                );
            }
            Err(e) => {
                let _ = app.emit(
                    "transfer-error",
                    DoneView {
                        direction: "kirim",
                        file_name,
                        detail: e,
                    },
                );
            }
        }
    });
    Ok(format!(
        "mulai kirim ke {target_name}, nunggu dia klik terima"
    ))
}

/// Mulai terima file dari picker perangkat (terutama HP: file dari
/// galeri/file manager nggak punya path yang bisa dibaca Rust).
#[tauri::command]
fn pick_begin(state: State<AppState>, name: String, size: u64) -> Result<String, String> {
    if size > arusin_core::MAX_FILE_SIZE {
        return Err("file kegedean, batas 50 GiB".into());
    }
    let clean = sanitize_file_name(&name).ok_or("nama file ngawur")?;
    let dir = state
        .inner
        .download_dir
        .parent()
        .map(|p| p.join("upload-singgah"))
        .unwrap_or_else(|| PathBuf::from("upload-singgah"));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = unique_path(&dir, &clean);
    std::fs::File::create(&path).map_err(|e| e.to_string())?;
    let id = new_device_id();
    state
        .inner
        .uploads
        .lock()
        .unwrap()
        .insert(id.clone(), (path, size, 0));
    Ok(id)
}

#[tauri::command]
fn pick_chunk(state: State<AppState>, id: String, data: String) -> Result<u64, String> {
    let bytes = BASE64.decode(data.as_bytes()).map_err(|e| e.to_string())?;
    let mut uploads = state.inner.uploads.lock().unwrap();
    let (path, expected, written) = uploads.get_mut(&id).ok_or("sesi pilih file kedaluwarsa")?;
    if *written + bytes.len() as u64 > *expected {
        return Err("data melebihi ukuran file yang dijanjikan".into());
    }
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&*path)
        .map_err(|e| e.to_string())?;
    file.write_all(&bytes).map_err(|e| e.to_string())?;
    *written += bytes.len() as u64;
    Ok(*written)
}

#[tauri::command]
fn pick_finish(state: State<AppState>, id: String) -> Result<String, String> {
    let (path, expected, written) = state
        .inner
        .uploads
        .lock()
        .unwrap()
        .remove(&id)
        .ok_or("sesi pilih file kedaluwarsa")?;
    if written != expected {
        let _ = std::fs::remove_file(&path);
        return Err(format!("file belum utuh ({written}/{expected} byte)"));
    }
    Ok(path.display().to_string())
}

#[tauri::command]
fn respond_offer(state: State<AppState>, offer_id: String, accept: bool) -> Result<(), String> {
    let sender = state
        .inner
        .pending
        .lock()
        .unwrap()
        .remove(&offer_id)
        .ok_or("tawaran itu udah kedaluwarsa")?;
    sender
        .send(accept)
        .map_err(|_| "pengirim udah pergi duluan".to_string())
}

#[tauri::command]
fn open_download_dir(state: State<AppState>) -> Result<(), String> {
    if cfg!(target_os = "android") {
        return Err("di HP buka aplikasi Files, masuk folder Download, lalu ArusinDrop".into());
    }
    let dir = &state.inner.download_dir;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("explorer");
        c.arg(dir);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(dir);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(dir);
        c
    };
    cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Scan bluetooth best-effort per OS. Hasilnya cuma daftar perangkat;
/// kirim file tetap lewat WiFi/LAN (lihat README).
#[tauri::command]
async fn scan_bluetooth() -> Result<Vec<BluetoothDevice>, String> {
    tauri::async_runtime::spawn_blocking(scan_bluetooth_blocking)
        .await
        .map_err(|e| e.to_string())?
}

fn scan_bluetooth_blocking() -> Result<Vec<BluetoothDevice>, String> {
    if cfg!(target_os = "android") {
        // MainActivity nulis daftar perangkat yang pernah dipasangkan
        // ke filesDir/bluetooth.json (butuh izin BLUETOOTH_CONNECT di
        // Android 12+; kalau ditolak daftarnya kosong + alasannya).
        // Ini BUKAN scan udara dan bukan kirim file, sama jujurnya
        // kayak Windows.
        let path = "/data/data/id.epep32.arusindrop/files/bluetooth.json";
        let text = std::fs::read_to_string(path).map_err(|_| {
            "daftar bluetooth HP belum siap. Izinkan izin bluetooth pas aplikasi minta, lalu buka lagi Arusin Drop."
                .to_string()
        })?;
        return serde_json::from_str(&text).map_err(|e| e.to_string());
    }
    if cfg!(windows) {
        let out = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Get-PnpDevice -Class Bluetooth | Select-Object FriendlyName,Status,InstanceId | ConvertTo-Json -Compress",
            ])
            .output()
            .map_err(|e| format!("PowerShell nggak bisa dijalankan: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "Get-PnpDevice gagal: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(parse_windows_pnp_bluetooth(&String::from_utf8_lossy(
            &out.stdout,
        )))
    } else if cfg!(target_os = "linux") {
        // Scan udara ~8 detik, lalu baca daftar yang terlihat.
        let scan = std::process::Command::new("bluetoothctl")
            .args(["--timeout", "8", "scan", "on"])
            .output();
        match scan {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(
                    "bluetoothctl nggak ketemu. Pasang paket bluez dulu (mis. sudo apt install bluez), terus coba lagi."
                        .into(),
                )
            }
            Err(e) => return Err(format!("bluetoothctl gagal jalan: {e}")),
            Ok(_) => {}
        }
        let out = std::process::Command::new("bluetoothctl")
            .arg("devices")
            .output()
            .map_err(|e| format!("bluetoothctl devices gagal: {e}"))?;
        Ok(parse_bluetoothctl_devices(&String::from_utf8_lossy(
            &out.stdout,
        )))
    } else {
        Err("scan bluetooth di OS ini belum didukung di v0.1 (Linux, Windows, Android saja)".into())
    }
}

// ---------------------------------------------------------------- latar

fn start_discovery(inner: Arc<Inner>) {
    let socket = match UdpSocket::bind(("0.0.0.0", inner.udp_port)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "arusin-drop: port discovery {} nggak bisa dipakai ({e}), discovery mati. \
                 Instance lain mungkin lagi jalan; ganti ARUSIN_DROP_UDP_PORT buat tes dua instance.",
                inner.udp_port
            );
            return;
        }
    };
    let _ = socket.set_broadcast(true);
    let _ = socket.set_read_timeout(Some(Duration::from_secs(1)));
    let socket = Arc::new(socket);

    // Pengumum: broadcast tiap 2 detik.
    {
        let socket = socket.clone();
        let inner = inner.clone();
        std::thread::spawn(move || loop {
            let announce = Announce::new(&inner.id, &inner.name.lock().unwrap(), inner.tcp_port);
            if let Ok(bytes) = serde_json::to_vec(&announce) {
                let _ = socket.send_to(&bytes, ("255.255.255.255", inner.udp_port));
                // Broadcast subnet /24 juga, sebagian router/AP lebih nurut ini.
                if let Some(IpAddr::V4(ip)) = local_ip() {
                    let o = ip.octets();
                    let subnet = std::net::Ipv4Addr::new(o[0], o[1], o[2], 255);
                    let _ = socket.send_to(&bytes, (subnet, inner.udp_port));
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        });
    }

    // Pendengar: catat peer, balas unicast sekali-sekali biar dua arah.
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            let Ok((n, src)) = socket.recv_from(&mut buf) else {
                continue; // timeout baca, lanjut dengar
            };
            let Some(announce) = parse_announce(&buf[..n]) else {
                continue;
            };
            if announce.id == inner.id {
                continue; // dengar diri sendiri
            }
            let is_new_or_stale = {
                let mut peers = inner.peers.lock().unwrap();
                let stale = peers
                    .get(&announce.id)
                    .map(|p| p.last_seen.elapsed() > Duration::from_secs(6))
                    .unwrap_or(true);
                peers.insert(
                    announce.id.clone(),
                    Peer {
                        name: announce.name.clone(),
                        ip: src.ip(),
                        tcp_port: announce.tcp_port,
                        last_seen: Instant::now(),
                    },
                );
                stale
            };
            if is_new_or_stale && !announce.reply {
                let mut reply =
                    Announce::new(&inner.id, &inner.name.lock().unwrap(), inner.tcp_port);
                reply.reply = true;
                if let Ok(bytes) = serde_json::to_vec(&reply) {
                    let _ = socket.send_to(&bytes, src);
                }
            }
        }
    });
}

fn start_transfer_server(app: AppHandle, inner: Arc<Inner>, listener: TcpListener) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let app = app.clone();
            let inner = inner.clone();
            std::thread::spawn(move || {
                let from_ip = stream
                    .peer_addr()
                    .map(|a| a.ip().to_string())
                    .unwrap_or_else(|_| "?".into());
                let _ = stream.set_read_timeout(Some(Duration::from_secs(300)));
                let current_name = Arc::new(Mutex::new(String::from("file")));
                let decide_name = current_name.clone();
                let decide_inner = inner.clone();
                let decide_app = app.clone();
                let mut decide = move |header: &arusin_core::OfferHeader, clean: &str| -> bool {
                    *decide_name.lock().unwrap() = clean.to_string();
                    let offer_id = new_device_id();
                    let (tx, rx) = mpsc::channel::<bool>();
                    decide_inner
                        .pending
                        .lock()
                        .unwrap()
                        .insert(offer_id.clone(), tx);
                    let _ = decide_app.emit(
                        "incoming-offer",
                        OfferView {
                            offer_id: offer_id.clone(),
                            file_name: clean.to_string(),
                            size: header.size,
                            sender_name: header.sender_name.clone(),
                            from_ip: from_ip.clone(),
                        },
                    );
                    // Tunggu klik terima/tolak maks 120 detik.
                    let decision = rx.recv_timeout(Duration::from_secs(120)).unwrap_or(false);
                    decide_inner.pending.lock().unwrap().remove(&offer_id);
                    decision
                };
                let progress_name = current_name.clone();
                let progress_app = app.clone();
                let mut progress = move |done: u64, total: u64| {
                    let _ = progress_app.emit(
                        "transfer-progress",
                        ProgressView {
                            direction: "terima",
                            file_name: progress_name.lock().unwrap().clone(),
                            done,
                            total,
                        },
                    );
                };
                match receive_file_over(stream, &inner.download_dir, &mut decide, &mut progress) {
                    Ok(path) => {
                        let _ = app.emit(
                            "transfer-done",
                            DoneView {
                                direction: "terima",
                                file_name: current_name.lock().unwrap().clone(),
                                detail: if cfg!(target_os = "android") {
                                    format!(
                                        "tersimpan di Download/ArusinDrop/{}",
                                        path.file_name()
                                            .map(|n| n.to_string_lossy().into_owned())
                                            .unwrap_or_default()
                                    )
                                } else {
                                    format!("tersimpan di {}", path.display())
                                },
                            },
                        );
                    }
                    Err(e) => {
                        // "ditolak penerima" itu keputusan user, bukan error.
                        let event = if e.contains("ditolak") {
                            "transfer-info"
                        } else {
                            "transfer-error"
                        };
                        let _ = app.emit(
                            event,
                            DoneView {
                                direction: "terima",
                                file_name: current_name.lock().unwrap().clone(),
                                detail: e,
                            },
                        );
                    }
                }
            });
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let udp_port = env_port("ARUSIN_DROP_UDP_PORT", DISCOVERY_PORT);
    let wanted_tcp = env_port("ARUSIN_DROP_TCP_PORT", TRANSFER_PORT);
    // Server TCP diikat duluan biar port aslinya yang diumumkan discovery.
    let mut listener = None;
    let mut tcp_port = wanted_tcp;
    for offset in 0..10u16 {
        let port = wanted_tcp.saturating_add(offset);
        if let Ok(l) = TcpListener::bind(("0.0.0.0", port)) {
            listener = Some(l);
            tcp_port = port;
            break;
        }
    }
    let listener = listener.expect("nggak ada port TCP bebas buat Arusin Drop");

    let inner = Arc::new(Inner {
        id: new_device_id(),
        name: Mutex::new(default_device_name()),
        peers: Mutex::new(HashMap::new()),
        pending: Mutex::new(HashMap::new()),
        uploads: Mutex::new(HashMap::new()),
        tcp_port,
        udp_port,
        download_dir: default_download_dir(),
    });

    tauri::Builder::default()
        .manage(AppState {
            inner: inner.clone(),
        })
        .invoke_handler(tauri::generate_handler![
            get_info,
            set_name,
            get_peers,
            send_file,
            pick_begin,
            pick_chunk,
            pick_finish,
            respond_offer,
            open_download_dir,
            scan_bluetooth
        ])
        .setup(move |app| {
            start_discovery(inner.clone());
            start_transfer_server(app.handle().clone(), inner.clone(), listener);
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("Arusin Drop gagal jalan");
}
