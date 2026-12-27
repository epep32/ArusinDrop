//! Inti protokol Arusin Drop (tanpa GUI, biar bisa dites loopback).
//!
//! Discovery: UDP broadcast JSON `Announce` tiap ~2 detik ke
//! `DISCOVERY_PORT`. Transfer: TCP, satu baris header JSON
//! (`OfferHeader`) diakhiri `\n`, penerima membalas satu baris
//! `{"accept":true|false}`, baru pengirim mengalirkan tepat `size`
//! byte mentah. Penerima wajib menyetujui dulu sebelum byte apa pun
//! ditulis ke disk.

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::net::{IpAddr, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const APP_ID: &str = "arusin-drop";
pub const PROTOCOL_VERSION: u32 = 1;
pub const DISCOVERY_PORT: u16 = 47831;
pub const TRANSFER_PORT: u16 = 47832;
/// Batas ukuran file yang masuk akal: 50 GiB. Di atas itu ditolak
/// sebelum penerima ditanya, biar header ngawur nggak bikin disk penuh.
pub const MAX_FILE_SIZE: u64 = 50 * 1024 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 8192;
const CHUNK: usize = 64 * 1024;

// ---------------------------------------------------------------- nama file

/// Bersihkan nama file dari pengirim supaya aman ditulis di folder tujuan.
/// Buang semua komponen path (`../`, `C:\`, `/etc/`), karakter terlarang
/// Windows, karakter kontrol, titik/spasi di ujung, dan nama reserved
/// Windows (CON, PRN, ...). Balikin `None` kalau hasilnya kosong.
pub fn sanitize_file_name(raw: &str) -> Option<String> {
    // Ambil komponen terakhir saja, pisah di / maupun \ (pengirim bisa
    // dari OS mana pun, jangan percaya separator-nya).
    let last = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut cleaned: String = last
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    cleaned = cleaned.trim().trim_matches('.').trim().to_string();
    if cleaned.is_empty() {
        return None;
    }
    // Nama reserved Windows: "CON", "con.txt", "LPT1" dst.
    let stem = cleaned.split('.').next().unwrap_or("").to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        cleaned = format!("_{cleaned}");
    }
    // Batasi panjang, pertahankan ekstensi kalau ada.
    const MAX_LEN: usize = 200;
    if cleaned.chars().count() > MAX_LEN {
        let (stem, ext) = match cleaned.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() && e.chars().count() <= 16 => {
                (s.to_string(), format!(".{e}"))
            }
            _ => (cleaned.clone(), String::new()),
        };
        let keep = MAX_LEN.saturating_sub(ext.chars().count());
        cleaned = stem.chars().take(keep).collect::<String>() + &ext;
    }
    Some(cleaned)
}

/// Path tujuan yang belum dipakai: `nama.ext`, `nama (1).ext`, dst.
pub fn unique_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (file_name.to_string(), String::new()),
    };
    for n in 1..10_000 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem} ({}){ext}", std::process::id()))
}

// ---------------------------------------------------------------- discovery

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Announce {
    pub app: String,
    pub v: u32,
    pub id: String,
    pub name: String,
    pub tcp_port: u16,
    /// true kalau ini balasan unicast, biar nggak ping-pong tanpa henti.
    #[serde(default)]
    pub reply: bool,
}

impl Announce {
    pub fn new(id: &str, name: &str, tcp_port: u16) -> Self {
        Self {
            app: APP_ID.into(),
            v: PROTOCOL_VERSION,
            id: id.into(),
            name: name.into(),
            tcp_port,
            reply: false,
        }
    }
    pub fn is_valid(&self) -> bool {
        self.app == APP_ID
            && self.v == PROTOCOL_VERSION
            && !self.id.is_empty()
            && self.id.len() <= 64
            && !self.name.trim().is_empty()
            && self.name.chars().count() <= 64
            && self.tcp_port != 0
    }
}

pub fn parse_announce(bytes: &[u8]) -> Option<Announce> {
    if bytes.len() > MAX_HEADER_BYTES {
        return None;
    }
    let a: Announce = serde_json::from_slice(bytes).ok()?;
    a.is_valid().then_some(a)
}

/// ID perangkat acak secukupnya (tanpa dependensi rand): waktu + pid di-hash.
pub fn new_device_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut x = (nanos as u64) ^ ((std::process::id() as u64) << 32) ^ 0x9e37_79b9_7f4a_7c15;
    // xorshift64*
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    format!("{:016x}", x.wrapping_mul(0x2545_f491_4f6c_dd1d))
}

/// IP lokal yang dipakai buat keluar jaringan (trik UDP connect, nggak
/// ada paket yang benar-benar dikirim).
pub fn local_ip() -> Option<IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    sock.local_addr().ok().map(|a| a.ip())
}

/// Nama perangkat bawaan dari environment / hostname.
pub fn default_device_name() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim();
            if !v.is_empty() {
                return v.chars().take(48).collect();
            }
        }
    }
    if let Ok(host) = std::fs::read_to_string("/etc/hostname") {
        let host = host.trim();
        if !host.is_empty() && host != "localhost" {
            return host.chars().take(48).collect();
        }
    }
    if cfg!(target_os = "android") {
        return "HP Arusin".into();
    }
    "perangkat-arusin".into()
}

/// Folder unduhan bawaan: `~/Downloads/ArusinDrop`
/// (Windows: `%USERPROFILE%\Downloads\ArusinDrop`).
/// Android: folder eksternal khusus aplikasi (tanpa izin storage);
/// MainActivity mempublikasikan file selesai ke `Download/ArusinDrop`
/// publik lewat MediaStore, jadi yang dilihat user tetap folder
/// Download biasa. Folder ini cuma tempat singgah (staging).
pub fn default_download_dir() -> PathBuf {
    if cfg!(target_os = "android") {
        return PathBuf::from(
            "/storage/emulated/0/Android/data/id.epep32.arusindrop/files/Download/ArusinDrop",
        );
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("Downloads").join("ArusinDrop")
}

// ---------------------------------------------------------------- transfer

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OfferHeader {
    pub app: String,
    pub v: u32,
    pub file_name: String,
    pub size: u64,
    pub sender_name: String,
}

impl OfferHeader {
    pub fn validate(&self) -> Result<String, String> {
        if self.app != APP_ID || self.v != PROTOCOL_VERSION {
            return Err("bukan protokol Arusin Drop versi ini".into());
        }
        if self.size > MAX_FILE_SIZE {
            return Err(format!(
                "ukuran {} byte melebihi batas {} GiB, ditolak",
                self.size,
                MAX_FILE_SIZE / (1024 * 1024 * 1024)
            ));
        }
        sanitize_file_name(&self.file_name)
            .ok_or_else(|| "nama file kosong/ngawur setelah dibersihkan".to_string())
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Decision {
    accept: bool,
}

fn write_line<W: Write>(w: &mut W, line: &str) -> io::Result<()> {
    w.write_all(line.as_bytes())?;
    w.write_all(b"\n")?;
    w.flush()
}

/// Baca satu baris header JSON, dibatasi `MAX_HEADER_BYTES`.
fn read_line_limited<R: Read>(reader: &mut BufReader<R>) -> io::Result<String> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let n = reader.read(&mut byte)?;
        if n == 0 {
            break;
        }
        if byte[0] == b'\n' {
            break;
        }
        buf.push(byte[0]);
        if buf.len() > MAX_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "header kepanjangan",
            ));
        }
    }
    String::from_utf8(buf)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "header bukan utf-8"))
}

pub type Progress<'a> = dyn FnMut(u64, u64) + Send + 'a;

/// Kirim satu file lewat stream yang sudah tersambung.
/// Balikin Ok(()) kalau penerima menerima dan semua byte terkirim,
/// Err dengan pesan yang bisa ditampilkan ke user kalau tidak.
pub fn send_file_over<S: Read + Write>(
    stream: &mut S,
    path: &Path,
    sender_name: &str,
    progress: &mut Progress,
) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("file nggak bisa dibaca: {e}"))?;
    if !meta.is_file() {
        return Err("yang dipilih bukan file biasa".into());
    }
    let size = meta.len();
    if size > MAX_FILE_SIZE {
        return Err(format!(
            "file kegedean ({} byte), batas {} GiB",
            size,
            MAX_FILE_SIZE / (1024 * 1024 * 1024)
        ));
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or("nama file nggak ketemu")?;
    let header = OfferHeader {
        app: APP_ID.into(),
        v: PROTOCOL_VERSION,
        file_name,
        size,
        sender_name: sender_name.chars().take(48).collect(),
    };
    let line = serde_json::to_string(&header).map_err(|e| e.to_string())?;
    write_line(stream, &line).map_err(|e| format!("gagal kirim tawaran: {e}"))?;

    // Tunggu keputusan penerima. Stream di-clone khusus TCP; di sini
    // pakai BufReader di atas referensi supaya sisa byte nggak hilang.
    let mut reader = BufReader::new(&mut *stream);
    let reply = read_line_limited(&mut reader)
        .map_err(|e| format!("nggak ada balasan dari penerima: {e}"))?;
    let decision: Decision =
        serde_json::from_str(reply.trim()).map_err(|_| "balasan penerima ngawur".to_string())?;
    if !decision.accept {
        return Err("ditolak penerima".into());
    }

    let mut file = File::open(path).map_err(|e| format!("file nggak bisa dibuka: {e}"))?;
    let mut sent: u64 = 0;
    let mut buf = vec![0u8; CHUNK];
    let mut last_report = Instant::now();
    progress(0, size);
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("gagal baca file: {e}"))?;
        if n == 0 {
            break;
        }
        stream
            .write_all(&buf[..n])
            .map_err(|e| format!("koneksi putus pas kirim: {e}"))?;
        sent += n as u64;
        if last_report.elapsed() >= Duration::from_millis(100) || sent == size {
            progress(sent, size);
            last_report = Instant::now();
        }
    }
    stream.flush().map_err(|e| e.to_string())?;
    if sent != size {
        return Err(format!("file berubah pas dikirim ({sent}/{size} byte)"));
    }
    progress(sent, size);
    Ok(())
}

/// Terima satu file dari stream yang sudah tersambung.
///
/// `decide(header, nama_bersih)` dipanggil SEBELUM byte file ditulis;
/// balikin false buat menolak (file nggak ditulis sama sekali).
/// File ditulis ke `<dir>/<nama>.part` dulu, baru di-rename setelah
/// semua byte utuh diterima. Balikin path akhir.
pub fn receive_file_over<S: Read + Write>(
    stream: S,
    dir: &Path,
    decide: &mut dyn FnMut(&OfferHeader, &str) -> bool,
    progress: &mut Progress,
) -> Result<PathBuf, String> {
    let mut reader = BufReader::with_capacity(CHUNK, stream);
    let line = read_line_limited(&mut reader).map_err(|e| format!("header rusak: {e}"))?;
    let header: OfferHeader =
        serde_json::from_str(line.trim()).map_err(|_| "header bukan JSON tawaran".to_string())?;
    let clean_name = header.validate()?;

    let accept = decide(&header, &clean_name);
    let reply = serde_json::to_string(&Decision { accept }).unwrap();
    write_line(reader.get_mut(), &reply).map_err(|e| format!("gagal balas tawaran: {e}"))?;
    if !accept {
        return Err("ditolak penerima".into());
    }

    std::fs::create_dir_all(dir).map_err(|e| format!("folder tujuan nggak bisa dibuat: {e}"))?;
    let final_path = unique_path(dir, &clean_name);
    let part_path = final_path.with_extension(match final_path.extension() {
        Some(ext) => format!("{}.part", ext.to_string_lossy()),
        None => "part".to_string(),
    });

    let result = (|| -> Result<(), String> {
        let mut out =
            File::create(&part_path).map_err(|e| format!("nggak bisa bikin file tujuan: {e}"))?;
        let mut remaining = header.size;
        let mut received: u64 = 0;
        let mut buf = vec![0u8; CHUNK];
        let mut last_report = Instant::now();
        progress(0, header.size);
        while remaining > 0 {
            let want = remaining.min(CHUNK as u64) as usize;
            let n = reader
                .read(&mut buf[..want])
                .map_err(|e| format!("koneksi putus pas terima: {e}"))?;
            if n == 0 {
                return Err(format!(
                    "pengirim berhenti di tengah ({received}/{} byte)",
                    header.size
                ));
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("gagal tulis ke disk: {e}"))?;
            received += n as u64;
            remaining -= n as u64;
            if last_report.elapsed() >= Duration::from_millis(100) || remaining == 0 {
                progress(received, header.size);
                last_report = Instant::now();
            }
        }
        out.flush().map_err(|e| e.to_string())?;
        Ok(())
    })();

    match result {
        Ok(()) => {
            std::fs::rename(&part_path, &final_path)
                .map_err(|e| format!("gagal finalisasi file: {e}"))?;
            Ok(final_path)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part_path);
            Err(e)
        }
    }
}

/// Sambung ke peer lalu kirim file (dipakai UI).
pub fn send_file_to(
    ip: IpAddr,
    port: u16,
    path: &Path,
    sender_name: &str,
    progress: &mut Progress,
) -> Result<(), String> {
    let addr = std::net::SocketAddr::new(ip, port);
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
        .map_err(|e| format!("nggak bisa nyambung ke {addr}: {e}"))?;
    // Nunggu user penerima klik terima bisa lama; jangan timeout buru-buru.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(180)));
    let _ = stream.set_nodelay(true);
    send_file_over(&mut stream, path, sender_name, progress)
}

// ---------------------------------------------------------------- bluetooth
//
// v0.1: bluetooth cuma buat MENEMUKAN perangkat sekitar, bukan kirim
// file (transfer tetap WiFi/LAN). Parser di sini murni teks biar bisa
// dites; perintah OS-nya dijalankan lapisan Tauri.

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BluetoothDevice {
    pub name: String,
    pub address: String,
    pub detail: String,
}

/// Parse keluaran `bluetoothctl devices`:
/// `Device AA:BB:CC:DD:EE:FF Nama Perangkat`
pub fn parse_bluetoothctl_devices(text: &str) -> Vec<BluetoothDevice> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("Device ") else {
            continue;
        };
        let mut parts = rest.splitn(2, ' ');
        let Some(addr) = parts.next() else { continue };
        if addr.len() != 17 || addr.matches(':').count() != 5 {
            continue;
        }
        let name = parts.next().unwrap_or("").trim();
        out.push(BluetoothDevice {
            name: if name.is_empty() {
                "(tanpa nama)".into()
            } else {
                name.into()
            },
            address: addr.to_string(),
            detail: "terlihat dari scan bluetoothctl".into(),
        });
    }
    out
}

/// Parse JSON dari PowerShell `Get-PnpDevice -Class Bluetooth |
/// Select-Object FriendlyName,Status,InstanceId | ConvertTo-Json`.
/// Ini daftar perangkat bluetooth yang dikenal Windows (pernah
/// dipasangkan/terpasang), BUKAN hasil scan udara langsung — UI dan
/// README menyebut ini apa adanya.
pub fn parse_windows_pnp_bluetooth(text: &str) -> Vec<BluetoothDevice> {
    #[derive(Deserialize)]
    struct Pnp {
        #[serde(rename = "FriendlyName")]
        friendly_name: Option<String>,
        #[serde(rename = "Status")]
        status: Option<String>,
        #[serde(rename = "InstanceId")]
        instance_id: Option<String>,
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    // ConvertTo-Json ngeluarin objek tunggal kalau hasilnya cuma satu.
    let items: Vec<Pnp> = match serde_json::from_str::<Vec<Pnp>>(trimmed) {
        Ok(v) => v,
        Err(_) => match serde_json::from_str::<Pnp>(trimmed) {
            Ok(one) => vec![one],
            Err(_) => return Vec::new(),
        },
    };
    items
        .into_iter()
        .filter_map(|p| {
            let name = p.friendly_name?.trim().to_string();
            if name.is_empty() {
                return None;
            }
            // InstanceId contoh: BTHENUM\DEV_AABBCCDDEEFF\...
            let address = p
                .instance_id
                .as_deref()
                .and_then(|id| id.split("DEV_").nth(1))
                .map(|tail| {
                    let hex: String = tail.chars().take(12).collect();
                    if hex.len() == 12 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                        (0..6)
                            .map(|i| hex[i * 2..i * 2 + 2].to_uppercase())
                            .collect::<Vec<_>>()
                            .join(":")
                    } else {
                        String::new()
                    }
                })
                .unwrap_or_default();
            Some(BluetoothDevice {
                name,
                address,
                detail: format!(
                    "dikenal Windows, status {}",
                    p.status.as_deref().unwrap_or("?")
                ),
            })
        })
        .collect()
}

// ---------------------------------------------------------------- tes

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn sanitasi_buang_path_traversal() {
        assert_eq!(sanitize_file_name("../../etc/passwd").unwrap(), "passwd");
        assert_eq!(
            sanitize_file_name("..\\..\\Windows\\evil.exe").unwrap(),
            "evil.exe"
        );
        assert_eq!(
            sanitize_file_name("/home/user/foto.jpg").unwrap(),
            "foto.jpg"
        );
        assert_eq!(
            sanitize_file_name("C:\\Users\\x\\dokumen.pdf").unwrap(),
            "dokumen.pdf"
        );
    }

    #[test]
    fn sanitasi_karakter_terlarang_dan_reserved() {
        assert_eq!(
            sanitize_file_name("a<b>c:d\"e|f?g*h.txt").unwrap(),
            "a_b_c_d_e_f_g_h.txt"
        );
        assert_eq!(sanitize_file_name("CON").unwrap(), "_CON");
        assert_eq!(sanitize_file_name("nul.txt").unwrap(), "_nul.txt");
        assert_eq!(sanitize_file_name("  nama.  ").unwrap(), "nama");
        assert!(sanitize_file_name("...").is_none());
        assert!(sanitize_file_name("").is_none());
        assert!(sanitize_file_name("../..").is_none());
    }

    #[test]
    fn sanitasi_batasi_panjang_simpan_ekstensi() {
        let long = format!("{}.zip", "a".repeat(300));
        let out = sanitize_file_name(&long).unwrap();
        assert_eq!(out.chars().count(), 200);
        assert!(out.ends_with(".zip"));
    }

    #[test]
    fn header_ukuran_ngawur_ditolak() {
        let h = OfferHeader {
            app: APP_ID.into(),
            v: PROTOCOL_VERSION,
            file_name: "x.bin".into(),
            size: MAX_FILE_SIZE + 1,
            sender_name: "tes".into(),
        };
        assert!(h.validate().is_err());
        let h2 = OfferHeader {
            size: 10,
            ..h.clone()
        };
        assert_eq!(h2.validate().unwrap(), "x.bin");
        let h3 = OfferHeader {
            app: "lain".into(),
            ..h2
        };
        assert!(h3.validate().is_err());
    }

    #[test]
    fn announce_parse_dan_validasi() {
        let a = Announce::new("abc123", "laptop-alvino", TRANSFER_PORT);
        let bytes = serde_json::to_vec(&a).unwrap();
        assert_eq!(parse_announce(&bytes).unwrap(), a);
        assert!(parse_announce(b"{\"app\":\"lain\"}").is_none());
        assert!(parse_announce(b"bukan json").is_none());
    }

    #[test]
    fn parse_bluetooth_linux_dan_windows() {
        let linux =
            "Device AA:BB:CC:DD:EE:FF HP Alvino\nDevice 11:22:33:44:55:66\nbukan baris device\n";
        let devs = parse_bluetoothctl_devices(linux);
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].name, "HP Alvino");
        assert_eq!(devs[0].address, "AA:BB:CC:DD:EE:FF");
        assert_eq!(devs[1].name, "(tanpa nama)");

        let win = r#"[{"FriendlyName":"Galaxy Buds","Status":"OK","InstanceId":"BTHENUM\\DEV_AABBCCDDEEFF\\7&123"},{"FriendlyName":"Bluetooth Adapter","Status":"OK","InstanceId":"USB\\VID_1234"}]"#;
        let devs = parse_windows_pnp_bluetooth(win);
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].address, "AA:BB:CC:DD:EE:FF");
        assert_eq!(devs[1].address, "");
        // Objek tunggal (bukan array) juga harus kebaca.
        let one = r#"{"FriendlyName":"Mouse","Status":"Unknown","InstanceId":"BTHENUM\\DEV_112233445566\\x"}"#;
        assert_eq!(
            parse_windows_pnp_bluetooth(one)[0].address,
            "11:22:33:44:55:66"
        );
        assert!(parse_windows_pnp_bluetooth("").is_empty());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("arusin-drop-test-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loopback_kirim_terima_utuh() {
        let src_dir = temp_dir("src");
        let dst_dir = temp_dir("dst");
        let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let src = src_dir.join("foto liburan.bin");
        std::fs::write(&src, &payload).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dst = dst_dir.clone();
        let receiver = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut decide = |h: &OfferHeader, clean: &str| {
                assert_eq!(h.size, 300_000);
                assert_eq!(clean, "foto liburan.bin");
                true
            };
            let mut prog = |_done: u64, _total: u64| {};
            receive_file_over(stream, &dst, &mut decide, &mut prog)
        });

        let mut sent_progress = Vec::new();
        let mut prog = |done: u64, total: u64| sent_progress.push((done, total));
        send_file_to(
            "127.0.0.1".parse().unwrap(),
            port,
            &src,
            "pengirim-tes",
            &mut prog,
        )
        .unwrap();
        let saved = receiver.join().unwrap().unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), payload);
        assert_eq!(sent_progress.last().unwrap(), &(300_000, 300_000));
    }

    #[test]
    fn loopback_ditolak_nggak_nulis_file() {
        let src_dir = temp_dir("src2");
        let dst_dir = temp_dir("dst2");
        let src = src_dir.join("rahasia.txt");
        std::fs::write(&src, b"isi rahasia").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dst = dst_dir.clone();
        let receiver = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut decide = |_h: &OfferHeader, _clean: &str| false;
            let mut prog = |_d: u64, _t: u64| {};
            receive_file_over(stream, &dst, &mut decide, &mut prog)
        });

        let mut prog = |_d: u64, _t: u64| {};
        let err =
            send_file_to("127.0.0.1".parse().unwrap(), port, &src, "tes", &mut prog).unwrap_err();
        assert!(err.contains("ditolak"), "error: {err}");
        assert!(receiver.join().unwrap().is_err());
        assert_eq!(std::fs::read_dir(&dst_dir).unwrap().count(), 0);
    }

    #[test]
    fn loopback_nama_jahat_dijinakkan() {
        // Header mentah dengan nama traversal, dikirim manual lewat TCP.
        let dst_dir = temp_dir("dst3");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dst = dst_dir.clone();
        let receiver = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut decide = |_h: &OfferHeader, clean: &str| {
                assert_eq!(clean, "jahat.txt");
                true
            };
            let mut prog = |_d: u64, _t: u64| {};
            receive_file_over(stream, &dst, &mut decide, &mut prog)
        });
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let header = OfferHeader {
            app: APP_ID.into(),
            v: PROTOCOL_VERSION,
            file_name: "../../../jahat.txt".into(),
            size: 4,
            sender_name: "penyerang".into(),
        };
        write_line(&mut stream, &serde_json::to_string(&header).unwrap()).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let reply = read_line_limited(&mut reader).unwrap();
        assert!(reply.contains("true"));
        stream.write_all(b"halo").unwrap();
        drop(stream);
        let saved = receiver.join().unwrap().unwrap();
        assert_eq!(saved.parent().unwrap(), dst_dir.as_path());
        assert_eq!(std::fs::read(&saved).unwrap(), b"halo");
    }
}
