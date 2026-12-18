# USB Mikrofon (Android -> Windows PC) Uygulama Planı

Bu belge, Android bir telefonu USB kablo (`adb reverse`) üzerinden Windows PC'de düşük gecikmeli, reklamsız ve sınırsız bir mikrofon olarak kullanmak için gereken masaüstü (Rust) ve mobil (Kotlin) uygulamalarının teknik mimarisini ve geliştirme adımlarını tanımlar.

---

## 1. Ortak Ses ve Ağ Sözleşmesi

İki uygulama arasında sıkıştırma (Opus vb.) yapmadan doğrudan ham PCM akışı kullanılır. USB üzerinden bant genişliği yüksek olduğu için 48kHz mono ses saniyede ~96 KB tutar; işlemci ve gecikme maliyeti sıfıra iner.

| Parametre | Değer | Açıklama |
| :--- | :--- | :--- |
| **Taşıma Katmanı** | TCP (`127.0.0.1:5000`) | `adb reverse` sadece TCP destekler; USB'de paket kaybı yoktur. |
| **Socket Ayarı** | `TCP_NODELAY = true` | Nagle algoritması kapatılır, gecikme düşer. |
| **Örnekleme Hızı** | `48000 Hz` | Windows VB-Cable ve Discord/OBS varsayılanıdır, resampling gerekmez. |
| **Kanal & Bit** | Mono (`1 ch`), `16-bit Signed LE` | Mikrofon sesi için standarttır; Rust tarafında stereo çıkışa kopyalanır. |
| **Paket Boyutu** | `10 ms` (480 örnek = 960 bayt) | Düşük gecikme ve düşük sistem çağrısı dengesi. |
| **El Sıkışma (Handshake)** | İlk 12 bayt başlık | `"PMIC"` (4B) + `sample_rate` (`u32 LE`) + `channels` (`u16 LE`) + `bits` (`u16 LE`). |

---

## 2. Masaüstü Uygulaması ve Sunucu (`desktop-rust/` — Windows)

Async runtime (`tokio`) kullanmadan 3 klasik OS thread'i ile deterministik ve sade bir yapı kurulur.

### Bağımlılıklar (Crates)
* `cpal`: WASAPI üzerinden `CABLE Input` cihazına ses basmak için.
* `ringbuf`: Kilit gerektirmeyen (lock-free) SPSC halka tamponu için.
* `eframe` / `egui` (veya `tray-icon`): Hafif masaüstü arayüzü / sistem tepsisi için.

### Thread Mimarisi
1. **ADB Watcher Thread (`adb.rs`):** Bağlantı yokken her 2 saniyede bir `adb devices` kontrolü yapar. Cihaz algılandığında otomatik olarak `adb reverse tcp:5000 tcp:5000` komutunu çalıştırır.
2. **TCP Alıcı Thread (`server.rs`):** `127.0.0.1:5000` portunu dinler, tek istemci kabul eder ve 12 baytlık başlığı doğrular. Gelen `i16 LE` baytlarını `f32` (`-1.0..1.0`) aralığına çevirir, yazılımsal gain/mute uygular ve `ringbuf` içine yazar.
3. **Ses Çıkış Thread (`audio.rs`):** `CABLE Input (VB-Audio Virtual Cable)` cihazını otomatik bulup açar. `ringbuf` içinden örnekleri okuyup çıkışa basar; cihaz 2 kanallı açıldıysa mono örneği sol ve sağ kanala aynen yazar.

### Cızırtı ve Saat Kayması (Clock Drift) Koruması
* `ringbuf` toplam kapasitesi **100 ms**, hedef doluluk (jitter buffer) **25 ms** olarak ayarlanır.
* Buffer doluluğu **60 ms** sınırını aşarsa (telefon saati PC'den mikroskobik olarak hızlıysa) eski örnekler atılarak doluluk tekrar **25 ms** seviyesine çekilir.
* Buffer boşalırsa (underrun) ses callback'i kilitlenmez, doğrudan `0.0` (sessizlik) basar.

### Klasör Yapısı
```text
desktop-rust/
├── Cargo.toml
├── src/
│   ├── main.rs        # Uygulama girişi ve UI/Tray döngüsü
│   ├── adb.rs         # adb.exe çağrıları ve otomatik reverse watcher
│   ├── server.rs      # TCP listener, handshake ve PCM -> f32 dönüşümü
│   └── audio.rs       # cpal cihaz seçimi (VB-Cable) ve ringbuf tüketici
└── bin/               # Dağıtım için taşınabilir adb.exe + 2 DLL dosyası
```

---

## 3. Android İstemcisi (`android-kotlin/` — Native APK)

Android 14 ve sonrası arka planda mikrofon kullanımı konusunda kısıtlayıcıdır; ekran kapandığında sesin kesilmemesi için `Foreground Service` en baştan doğru yapılandırılmalıdır.

### Hedef Sürümler ve İzinler
* **SDK:** `minSdk = 26`, `targetSdk = 35`
* **Manifest İzinleri:**
  * `android.permission.RECORD_AUDIO`
  * `android.permission.INTERNET`
  * `android.permission.FOREGROUND_SERVICE`
  * `android.permission.FOREGROUND_SERVICE_MICROPHONE`
  * `android.permission.POST_NOTIFICATIONS`
  * `android.permission.WAKE_LOCK` (ekran kapalıyken CPU uyumasını önlemek için)

### Çekirdek Bileşenler
* **`MicForegroundService.kt`:** `foregroundServiceType="microphone"` ile başlar, kalıcı bildirim gösterir ve kısmi `WakeLock` tutar. Ses okuma thread'inin önceliğini `Process.THREAD_PRIORITY_URGENT_AUDIO` olarak ayarlar.
* **`AudioStreamer.kt`:**
  * `AudioRecord` için varsayılan kaynak olarak `AudioSource.VOICE_COMMUNICATION` kullanır (cihazın donanımsal gürültü engelleme ve yankı iptali aktif olur). İsteğe bağlı olarak ham ses için `AudioSource.UNPROCESSED` / `MIC` seçeneği sunar.
  * `127.0.0.1:5000` adresine `tcpNoDelay = true` ile bağlanır.
  * Kablo çıkar veya PC uygulaması kapanırsa `IOException` yakalar, 1 saniye bekleyip otomatik yeniden bağlanır.
* **`MainActivity.kt` (Jetpack Compose):** İzin isteme akışı, tek büyük Başlat/Durdur düğmesi, bağlantı durumu göstergesi, canlı ses çubuğu, lokal Mute ve ses kaynağı (İşlenmiş / Ham) anahtarı.

### Klasör Yapısı
```text
android-kotlin/app/src/main/java/com/local/micdroid/
├── MainActivity.kt         # İzin isteme ve minimal Compose arayüzü
├── MicForegroundService.kt # Kalıcı bildirim, WakeLock ve servis yaşam döngüsü
└── AudioStreamer.kt        # AudioRecord okuma + TCP soket + reconnect döngüsü
```

---

## 4. Uygulama ve Geliştirme Sırası

1. **Ortam Hazırlığı (~15 dk):**
   * Windows'a **VB-Cable** kur ve ses ayarlarında `CABLE Input` ile `CABLE Output` cihazlarının `48000 Hz` olduğunu doğrula.
   * Telefonda **USB Hata Ayıklama** aç ve PC'de `adb devices` çıktısında cihazı gör.
2. **Rust Sunucu MVP — CLI (~1 saat):**
   * `desktop-rust` projesini oluştur; `127.0.0.1:5000` dinleyip `ringbuf` üzerinden `CABLE Input`'a ses bas.
   * Android'e geçmeden önce 440 Hz sinüs dalgası yollayan basit bir test script'i ile Windows'ta `CABLE Output` mikrofon çubuğunun oynadığını doğrula.
3. **Android APK MVP (~1–2 saat):**
   * İzinleri, `MicForegroundService` ve `AudioStreamer` sınıflarını yaz.
   * PC'de manuel `adb reverse tcp:5000 tcp:5000` çalıştırıp APK'yı yükle (`adb install`).
   * Ekranı kilitleyip 5 dakika boyunca sesin kesilmediğini test et.
4. **Otomatik ADB Tüneli ve Drift Koruması (~45 dk):**
   * Rust tarafına `adb.rs` watcher modülünü ve `audio.rs` içine 60 ms taşma kırpma kuralını ekle.
   * Android tarafında kablo çıkıp takıldığında otomatik bağlanma döngüsünü test et.
5. **Arayüz ve Paketleme (~1 saat — Opsiyonel):**
   * Masaüstü tarafına `egui` veya sistem tepsisi (gain, mute, bağlantı durumu, canlı seviye göstergesi) ekle.
   * Android için `assembleRelease` ile imzalı APK üret ve PC tarafını `adb.exe` ile tek klasörde topla.