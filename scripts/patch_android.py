#!/usr/bin/env python3
"""Tambal proyek Android hasil `tauri android init` buat Arusin Drop.

Proyek `src-tauri/gen/android` dibuat ulang di CI tiap build (nggak
ikut repo), jadi penyesuaian Android-nya hidup di sini:

1. AndroidManifest: izin jaringan (UDP broadcast/TCP), multicast
   WiFi (tanpa ini broadcast discovery disaring driver WiFi HP),
   bluetooth seperlunya, storage lama buat Android <=9.
2. MainActivity ditulis ulang: pegang WifiManager.MulticastLock
   selama aplikasi hidup, minta izin runtime bluetooth/storage,
   nulis daftar bluetooth yang pernah dipasangkan ke
   filesDir/bluetooth.json (dibaca command Rust scan_bluetooth),
   dan mempublikasikan file selesai dari folder singgah eksternal
   aplikasi ke Download/ArusinDrop publik lewat MediaStore
   (Android 10+, tanpa izin storage) atau folder Download langsung
   (Android 9 ke bawah, izin WRITE_EXTERNAL_STORAGE).

Jalankan sesudah `tauri android init`, sebelum build. Idempoten:
manifest dicek per izin, MainActivity ditulis deterministik.
"""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
ANDROID = ROOT / "src-tauri" / "gen" / "android"

PERMISSIONS = [
    '<uses-permission android:name="android.permission.INTERNET" />',
    '<uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" />',
    '<uses-permission android:name="android.permission.ACCESS_WIFI_STATE" />',
    '<uses-permission android:name="android.permission.CHANGE_WIFI_MULTICAST_STATE" />',
    '<uses-permission android:name="android.permission.BLUETOOTH" android:maxSdkVersion="30" />',
    '<uses-permission android:name="android.permission.BLUETOOTH_ADMIN" android:maxSdkVersion="30" />',
    '<uses-permission android:name="android.permission.BLUETOOTH_SCAN" android:usesPermissionFlags="neverForLocation" />',
    '<uses-permission android:name="android.permission.BLUETOOTH_CONNECT" />',
    '<uses-permission android:name="android.permission.ACCESS_FINE_LOCATION" android:maxSdkVersion="30" />',
    '<uses-permission android:name="android.permission.WRITE_EXTERNAL_STORAGE" android:maxSdkVersion="28" />',
    '<uses-feature android:name="android.hardware.bluetooth" android:required="false" />',
    '<uses-feature android:name="android.hardware.wifi" android:required="false" />',
]

MAIN_ACTIVITY = '''package {package}

import android.Manifest
import android.bluetooth.BluetoothManager
import android.content.ContentValues
import android.content.Context
import android.content.pm.PackageManager
import android.media.MediaScannerConnection
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.provider.MediaStore
import android.webkit.MimeTypeMap
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import java.io.File
import org.json.JSONArray
import org.json.JSONObject

// Ditulis scripts/patch_android.py. Jangan edit hasil generate ini;
// ubah script-nya.
class MainActivity : TauriActivity() {{
    private var multicastLock: WifiManager.MulticastLock? = null
    @Volatile private var hidup = true

    override fun onCreate(savedInstanceState: Bundle?) {{
        super.onCreate(savedInstanceState)
        // Tanpa MulticastLock, driver WiFi HP menyaring paket
        // broadcast/multicast dan discovery UDP nggak akan dengar
        // perangkat lain.
        try {{
            val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
            multicastLock = wifi.createMulticastLock("arusin-drop").apply {{
                setReferenceCounted(false)
                acquire()
            }}
        }} catch (e: Exception) {{ /* discovery manual pakai IP tetap jalan */ }}
        mintaIzin()
        Thread {{
            while (hidup) {{
                try {{
                    tulisBluetoothJson()
                    publikasikanUnduhan()
                }} catch (e: Exception) {{ /* coba lagi putaran berikut */ }}
                Thread.sleep(3000)
            }}
        }}.start()
    }}

    override fun onDestroy() {{
        hidup = false
        try {{ multicastLock?.release() }} catch (e: Exception) {{}}
        super.onDestroy()
    }}

    private fun mintaIzin() {{
        val perlu = mutableListOf<String>()
        if (Build.VERSION.SDK_INT >= 31) {{
            perlu += Manifest.permission.BLUETOOTH_CONNECT
            perlu += Manifest.permission.BLUETOOTH_SCAN
        }} else {{
            perlu += Manifest.permission.ACCESS_FINE_LOCATION
        }}
        if (Build.VERSION.SDK_INT <= 28) {{
            perlu += Manifest.permission.WRITE_EXTERNAL_STORAGE
        }}
        val belum = perlu.filter {{
            ContextCompat.checkSelfPermission(this, it) != PackageManager.PERMISSION_GRANTED
        }}
        if (belum.isNotEmpty()) {{
            ActivityCompat.requestPermissions(this, belum.toTypedArray(), 47831)
        }}
    }}

    // Daftar perangkat bluetooth yang PERNAH dipasangkan (bukan scan
    // udara, bukan kirim file). Rust membacanya di scan_bluetooth.
    private fun tulisBluetoothJson() {{
        val arr = JSONArray()
        try {{
            val manager = getSystemService(Context.BLUETOOTH_SERVICE) as? BluetoothManager
            val adapter = manager?.adapter
            if (adapter != null) {{
                for (dev in adapter.bondedDevices ?: emptySet()) {{
                    val nama = try {{ dev.name }} catch (e: SecurityException) {{ null }}
                    arr.put(JSONObject()
                        .put("name", nama ?: "(tanpa nama)")
                        .put("address", dev.address ?: "")
                        .put("detail", "pernah dipasangkan ke HP ini"))
                }}
            }}
        }} catch (e: SecurityException) {{
            // Izin bluetooth ditolak: daftar kosong, UI bilang jujur.
        }}
        File(filesDir, "bluetooth.json").writeText(arr.toString())
    }}

    // File terima singgah di folder eksternal khusus aplikasi;
    // publikasikan ke Download/ArusinDrop publik biar gampang
    // ditemukan di aplikasi Files, lalu hapus singgahnya.
    private fun publikasikanUnduhan() {{
        val singgah = File(getExternalFilesDir(null), "Download/ArusinDrop")
        val files = singgah.listFiles() ?: return
        for (file in files) {{
            if (!file.isFile || file.name.endsWith(".part")) continue
            // Tunggu ukuran stabil sebentar biar nggak nyalin file
            // yang lagi ditulis penerima.
            val ukuran = file.length()
            Thread.sleep(400)
            if (!file.exists() || file.length() != ukuran) continue
            if (publikasikan(file)) file.delete()
        }}
    }}

    private fun publikasikan(file: File): Boolean {{
        return try {{
            if (Build.VERSION.SDK_INT >= 29) {{
                val ext = file.extension.lowercase()
                val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
                    ?: "application/octet-stream"
                val values = ContentValues().apply {{
                    put(MediaStore.Downloads.DISPLAY_NAME, file.name)
                    put(MediaStore.Downloads.MIME_TYPE, mime)
                    put(MediaStore.Downloads.RELATIVE_PATH, "Download/ArusinDrop")
                    put(MediaStore.Downloads.IS_PENDING, 1)
                }}
                val uri = contentResolver.insert(
                    MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: return false
                contentResolver.openOutputStream(uri)?.use {{ out ->
                    file.inputStream().use {{ it.copyTo(out) }}
                }} ?: return false
                values.clear()
                values.put(MediaStore.Downloads.IS_PENDING, 0)
                contentResolver.update(uri, values, null, null)
                true
            }} else {{
                val tujuan = File(
                    Environment.getExternalStoragePublicDirectory(
                        Environment.DIRECTORY_DOWNLOADS), "ArusinDrop")
                if (!tujuan.exists() && !tujuan.mkdirs()) return false
                var dest = File(tujuan, file.name)
                var n = 1
                while (dest.exists()) {{
                    dest = File(tujuan, file.nameWithoutExtension + " (" + n + ")" +
                        if (file.extension.isEmpty()) "" else "." + file.extension)
                    n++
                }}
                file.inputStream().use {{ input ->
                    dest.outputStream().use {{ input.copyTo(it) }}
                }}
                MediaScannerConnection.scanFile(
                    this, arrayOf(dest.absolutePath), null, null)
                true
            }}
        }} catch (e: Exception) {{
            false
        }}
    }}
}}
'''


def patch_manifest() -> None:
    manifest = ANDROID / "app" / "src" / "main" / "AndroidManifest.xml"
    if not manifest.exists():
        sys.exit(f"AndroidManifest nggak ketemu: {manifest} (jalanin tauri android init dulu)")
    text = manifest.read_text()
    tambah = [p for p in PERMISSIONS
              if re.search(r'android:name="([^"]+)"', p).group(1) not in text]
    if tambah:
        sisip = "\n    " + "\n    ".join(tambah) + "\n"
        if "</manifest>" not in text:
            sys.exit("AndroidManifest nggak punya </manifest>, formatnya berubah?")
        text = text.replace("</manifest>", sisip + "</manifest>")
        manifest.write_text(text)
    print(f"manifest: {len(tambah)} izin/fitur ditambah, sisanya sudah ada")


def patch_main_activity() -> None:
    candidates = list(ANDROID.glob("app/src/main/java/**/MainActivity.kt"))
    if not candidates:
        sys.exit("MainActivity.kt nggak ketemu di gen/android (jalanin tauri android init dulu)")
    path = candidates[0]
    old = path.read_text()
    m = re.search(r"^package\s+([\w.]+)", old, re.M)
    if not m:
        sys.exit(f"package MainActivity nggak kebaca: {path}")
    path.write_text(MAIN_ACTIVITY.format(package=m.group(1)))
    print(f"MainActivity ditulis ulang: {path.relative_to(ROOT)} (package {m.group(1)})")


if __name__ == "__main__":
    patch_manifest()
    patch_main_activity()
