// Arusin Drop — UI vanilla JS. Semua kerja beneran ada di Rust:
// discovery UDP, server TCP, scan bluetooth. Di sini cuma tampilkan
// keadaan + teruskan klik user.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
let chosenPath = "";

function fmtBytes(n) {
  if (n < 1024) return n + " B";
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let v = n;
  for (const u of units) {
    v /= 1024;
    if (v < 1024) return v.toFixed(v >= 100 ? 0 : 1) + " " + u;
  }
  return v.toFixed(1) + " PiB";
}

function baseName(path) {
  return path.split(/[\\/]/).pop() || path;
}

function setChosen(path) {
  chosenPath = path.trim();
  $("file-path").value = chosenPath;
  $("chosen-file").textContent = chosenPath
    ? "dipilih: " + baseName(chosenPath)
    : "belum ada file dipilih";
}

// ------------------------------------------------------------- info + nama
async function loadInfo() {
  try {
    const info = await invoke("get_info");
    $("my-name").value = info.name;
    $("my-info").textContent =
      "IP " + (info.ip || "nggak ketemu") + " · port terima " + info.tcp_port +
      " · discovery UDP " + info.udp_port;
    $("download-dir").textContent = info.download_dir;
    $("version-line").textContent = "Arusin Drop v0.1.0 · " + info.os;
  } catch (e) {
    $("my-info").textContent = "gagal baca info perangkat: " + e;
  }
}

$("save-name").addEventListener("click", async () => {
  try {
    const name = await invoke("set_name", { name: $("my-name").value });
    $("my-name").value = name;
    flash($("save-name"), "tersimpan");
  } catch (e) {
    alert(e);
  }
});

function flash(btn, text) {
  const old = btn.textContent;
  btn.textContent = text;
  setTimeout(() => (btn.textContent = old), 1400);
}

// ------------------------------------------------------------- pilih file
$("file-path").addEventListener("input", (e) => setChosen(e.target.value));

// Picker perangkat (jalur utama di HP): file dibaca potong-potong,
// dikirim base64 ke Rust, ditulis ke folder singgah, lalu path
// singgahnya yang dipakai buat kirim TCP. File gede = nyalin dulu,
// jadi butuh ruang kosong kira-kira sebesar file-nya.
$("pick-file").addEventListener("click", () => $("file-picker").click());
$("file-picker").addEventListener("change", async (e) => {
  const file = e.target.files && e.target.files[0];
  e.target.value = "";
  if (!file) return;
  const btn = $("pick-file");
  btn.disabled = true;
  try {
    const id = await invoke("pick_begin", { name: file.name, size: file.size });
    const CHUNK = 512 * 1024;
    for (let off = 0; off < file.size; off += CHUNK) {
      const buf = new Uint8Array(await file.slice(off, off + CHUNK).arrayBuffer());
      let bin = "";
      for (let i = 0; i < buf.length; i += 32768) {
        bin += String.fromCharCode.apply(null, buf.subarray(i, i + 32768));
      }
      await invoke("pick_chunk", { id, data: btoa(bin) });
      $("chosen-file").textContent =
        "nyalin " + file.name + " ... " + Math.floor(((off + buf.length) / file.size) * 100) + "%";
    }
    const path = await invoke("pick_finish", { id });
    setChosen(path);
    $("chosen-file").textContent =
      "dipilih: " + file.name + " (" + fmtBytes(file.size) + "), siap kirim";
  } catch (err) {
    $("chosen-file").textContent = "gagal pilih file: " + err;
  } finally {
    btn.disabled = false;
  }
});

// Drag-drop dari OS lewat event Tauri (path aslinya ikut, bukan cuma nama).
listen("tauri://drag-enter", () => $("drop-zone").classList.add("dragging"));
listen("tauri://drag-over", () => $("drop-zone").classList.add("dragging"));
listen("tauri://drag-leave", () => $("drop-zone").classList.remove("dragging"));
listen("tauri://drag-drop", (event) => {
  $("drop-zone").classList.remove("dragging");
  const paths = (event.payload && event.payload.paths) || [];
  if (paths.length > 0) setChosen(paths[0]);
  if (paths.length > 1) {
    addActivity("info", baseName(paths[0]),
      "v0.1 kirim satu file sekali jalan, yang dipakai file pertama. " +
      (paths.length - 1) + " file lain dilewati.");
  }
});

// ------------------------------------------------------------- peer + kirim
async function refreshPeers() {
  let peers = [];
  try {
    peers = await invoke("get_peers");
  } catch (e) {
    return;
  }
  const list = $("peer-list");
  list.innerHTML = "";
  $("peer-empty").hidden = peers.length > 0;
  for (const peer of peers) {
    const li = document.createElement("li");
    const dot = document.createElement("span");
    dot.className = "peer-dot";
    const meta = document.createElement("div");
    meta.className = "peer-meta";
    const name = document.createElement("div");
    name.className = "peer-name";
    name.textContent = peer.name;
    const addr = document.createElement("div");
    addr.className = "peer-addr";
    addr.textContent = peer.ip + " · port " + peer.tcp_port;
    meta.append(name, addr);
    const btn = document.createElement("button");
    btn.className = "btn";
    btn.textContent = "kirim ke sini";
    btn.addEventListener("click", () => sendTo({ peerId: peer.id }));
    li.append(dot, meta, btn);
    list.appendChild(li);
  }
}

async function sendTo(target) {
  if (!chosenPath) {
    alert("pilih file dulu (ketuk pilih file, seret ke kotak, atau tempel path-nya)");
    return;
  }
  try {
    const msg = await invoke("send_file", {
      path: chosenPath,
      peerId: target.peerId || null,
      ip: target.ip || null,
      port: target.port || null,
    });
    addActivity("kirim", baseName(chosenPath), msg);
  } catch (e) {
    addActivity("error", baseName(chosenPath), String(e));
  }
}

$("send-manual").addEventListener("click", () => {
  const ip = $("manual-ip").value.trim();
  const port = parseInt($("manual-port").value, 10) || 47832;
  if (!ip) {
    alert("isi IP tujuannya dulu");
    return;
  }
  sendTo({ ip, port });
});

// ------------------------------------------------------------- tawaran masuk
listen("incoming-offer", (event) => {
  const offer = event.payload;
  $("offer-card").hidden = false;
  const box = document.createElement("div");
  box.className = "offer";
  box.id = "offer-" + offer.offer_id;

  const file = document.createElement("div");
  file.className = "file";
  file.textContent = offer.file_name + " (" + fmtBytes(offer.size) + ")";
  const from = document.createElement("div");
  from.className = "muted small";
  from.textContent = "dari " + offer.sender_name + " (" + offer.from_ip + "). " +
    "file belum ditulis apa-apa, nunggu keputusanmu (maks 2 menit).";
  const row = document.createElement("div");
  row.className = "row";
  const accept = document.createElement("button");
  accept.className = "btn";
  accept.textContent = "terima";
  const reject = document.createElement("button");
  reject.className = "btn reject";
  reject.textContent = "tolak";
  const answer = async (yes) => {
    accept.disabled = reject.disabled = true;
    try {
      await invoke("respond_offer", { offerId: offer.offer_id, accept: yes });
    } catch (e) {
      addActivity("error", offer.file_name, String(e));
    }
    box.remove();
    if ($("offer-list").children.length === 0) $("offer-card").hidden = true;
  };
  accept.addEventListener("click", () => answer(true));
  reject.addEventListener("click", () => answer(false));
  row.append(accept, reject);
  box.append(file, from, row);
  $("offer-list").appendChild(box);
});

// ------------------------------------------------------------- aktivitas
const activityBars = new Map(); // "kirim:nama" -> elemen

function addActivity(kind, fileName, detail) {
  $("activity-empty").hidden = true;
  const item = document.createElement("div");
  item.className = "activity-item" + (kind === "error" ? " error" : "");
  const head = document.createElement("div");
  head.className = "activity-head";
  const file = document.createElement("span");
  file.className = "file";
  file.textContent = (kind === "terima" ? "terima: " : kind === "kirim" ? "kirim: " : "") + fileName;
  const pct = document.createElement("span");
  pct.className = "muted";
  head.append(file, pct);
  const bar = document.createElement("div");
  bar.className = "bar";
  const fill = document.createElement("div");
  bar.appendChild(fill);
  const det = document.createElement("div");
  det.className = "activity-detail";
  det.textContent = detail || "";
  item.append(head, bar, det);
  $("activity").prepend(item);
  return { item, fill, pct, det };
}

function barFor(direction, fileName) {
  const key = direction + ":" + fileName;
  if (!activityBars.has(key)) {
    activityBars.set(key, addActivity(direction, fileName, ""));
  }
  return activityBars.get(key);
}

listen("transfer-progress", (event) => {
  const p = event.payload;
  const bar = barFor(p.direction, p.file_name);
  const pct = p.total > 0 ? Math.floor((p.done / p.total) * 100) : 100;
  bar.fill.style.width = pct + "%";
  bar.pct.textContent = pct + "%";
  bar.det.textContent = fmtBytes(p.done) + " dari " + fmtBytes(p.total);
});

function finishActivity(kind) {
  return (event) => {
    const d = event.payload;
    const bar = barFor(d.direction, d.file_name);
    if (kind === "done") {
      bar.fill.style.width = "100%";
      bar.pct.textContent = "selesai";
    } else if (kind === "error") {
      bar.item.classList.add("error");
      bar.pct.textContent = "gagal";
    } else {
      bar.pct.textContent = "info";
    }
    bar.det.textContent = d.detail;
    activityBars.delete(d.direction + ":" + d.file_name);
  };
}
listen("transfer-done", finishActivity("done"));
listen("transfer-error", finishActivity("error"));
listen("transfer-info", finishActivity("info"));

$("open-folder").addEventListener("click", async () => {
  try {
    await invoke("open_download_dir");
  } catch (e) {
    alert("nggak bisa buka folder: " + e);
  }
});

// ------------------------------------------------------------- bluetooth
$("scan-bt").addEventListener("click", async () => {
  const btn = $("scan-bt");
  btn.disabled = true;
  $("bt-status").textContent = "lagi scan, tunggu sebentar (linux bisa ~8 detik)...";
  $("bt-list").innerHTML = "";
  try {
    const devices = await invoke("scan_bluetooth");
    $("bt-status").textContent = devices.length
      ? devices.length + " perangkat ketemu. ingat, ini cuma daftar temuan, kirim file tetap lewat wifi."
      : "nggak ada perangkat bluetooth yang ketemu.";
    for (const dev of devices) {
      const li = document.createElement("li");
      const meta = document.createElement("div");
      meta.className = "peer-meta";
      const name = document.createElement("div");
      name.className = "peer-name";
      name.textContent = dev.name;
      const addr = document.createElement("div");
      addr.className = "peer-addr";
      addr.textContent = (dev.address ? dev.address + " · " : "") + dev.detail;
      meta.append(name, addr);
      li.appendChild(meta);
      $("bt-list").appendChild(li);
    }
  } catch (e) {
    $("bt-status").textContent = String(e);
  } finally {
    btn.disabled = false;
  }
});

// ------------------------------------------------------------- mulai
loadInfo();
refreshPeers();
setInterval(refreshPeers, 2000);
