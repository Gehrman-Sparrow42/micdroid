# Wi-Fi Desteği: Tasarım ve Uygulama Planı

> Durum: **Faz 0, 1, 2, 4, 5 uygulandı, Faz 6 kısa testlerle yapıldı** (bkz. §14; QR eşleştirme yok, keşif mDNS yerine UDP yayını, USB v1'de kaldı). Faz 3 (Opus) ölçümlere dayanarak ertelendi. Hedef sürüm: protokol v2, masaüstü 0.3, Android 0.3.
> Kararlar: gecikme ön ayarları seçilebilir (§6.5), QR eşleştirme ilk sürümde var (§4.4),
> ham PCM Wi-Fi'da seçenek olarak kalıyor (§7).
> Bu belge USB sürümünün (protokol v1, `docs/PROTOCOL.md`) üzerine kurulur; mevcut
> ses zinciri (yakalama → drift düzeltici → limiter/gate → VB-Cable) korunur, yalnızca
> **taşıma katmanı** genişler.

---

## 1. Hedefler

| # | Hedef | Ölçüt |
|---|---|---|
| H1 | Kablosuz, kararlı ses | 5 GHz ağda, ekran kapalı 30 dk: duyulur kesinti 0, PLC olayı < %0.5 |
| H2 | Düşük gecikme | 5 GHz: uçtan uca medyan ≤ 70 ms, p95 ≤ 100 ms |
| H3 | Sıfır sürtünme | İlk eşleştirme USB'yle otomatik; sonra telefon "Başlat" → PC'yi kendisi bulur |
| H4 | Güvenlik | Ağdaki başka cihaz sesi **dinleyemez** ve kanala **ses enjekte edemez** |
| H5 | USB'den geri adım yok | USB yolu aynı veya daha iyi gecikme/kalite; tek kod yolu |
| H6 | Kaynak dostu | Telefon ek CPU < %3 (tek çekirdek), PC < %1; Wi-Fi kilidi sadece aktarımda |

Kapsam dışı (şimdilik): internet üzerinden (NAT arkası) bağlantı, birden fazla telefonu
aynı anda miksleme, PC → telefon ses (kulaklık modu).

---

## 2. Neden bu tasarım? (seçilen / elenen yaklaşımlar)

| Seçenek | Karar | Gerekçe |
|---|---|---|
| Kablosuz ADB + mevcut TCP | **Elendi** (sadece ölçüm için) | HyperOS ağ değişince/yeniden başlatınca kapatıyor; TCP kayıpta 100–300 ms takılır |
| Ses için TCP | **Elendi** | Head-of-line blocking: tek kayıp paketi arkasındaki her şeyi bekletir |
| WebRTC | **Elendi** | Çok ağır (ICE/DTLS/SRTP/SDP), LAN için gereksiz; Rust+Android entegrasyonu büyük |
| Standart RTP/SRTP | **Elendi** | SRTP kütüphaneleri ağır; bizim ihtiyacımız 16 baytlık sade başlık |
| **UDP ses + TCP kontrol, Opus, AES-GCM** | **Seçildi** | Kayıpta beklemez, kodek kayıp telafisi yapar, şifreleme maliyeti ihmal edilebilir |
| Ham PCM (Wi-Fi'da) | **Seçenek** (varsayılan değil) | 768 kbit/s; havada 6× fazla yer kaplar, kodek tabanlı kayıp telafisi yok |
| Opus | **Varsayılan (Wi-Fi)** | 10 ms çerçeve, 96 kbit/s'te konuşma için şeffaf; yerleşik PLC + FEC |
| Eşleştirme: QR | **İlk sürümde var** | USB'siz eşleştirme için; kamera izni yalnızca QR ekranı açılınca istenir |
| **Eşleştirme: USB üzerinden** | **Birincil** | Kullanıcı zaten USB kullanıyor; fiziksel erişim = güven; sıfır arayüz |
| PIN ile eşleştirme | **Elendi** | Kısa PIN, PAKE olmadan çevrimdışı kaba kuvvete açık |

---

## 3. Mimari

```
Android                                                 Windows (micdroid.exe)
┌───────────────────────────────┐                      ┌──────────────────────────────────────┐
│ Capture (AAudio/AudioRecord)  │                      │ ControlServer (TCP :5000)            │
│   │ 10 ms, 48 kHz mono i16    │   TCP kontrol (JSON) │   auth, config, raporlar, ping       │
│   ▼                           │◄────────────────────►│                                      │
│ Encoder (Opus | PCM)          │                      │ AudioReceiver (UDP :5001)            │
│   ▼                           │   UDP ses (şifreli)  │   decrypt → replay check → reorder   │
│ Packetizer + AES-GCM          │─────────────────────►│   ▼                                  │
│   ▼                           │                      │ PlayoutBuffer (paket tabanlı)        │
│ Transport                     │                      │   Opus decode / FEC / PLC            │
│   ├─ UdpTransport (Wi-Fi)     │                      │   ▼                                  │
│   └─ TcpTransport (USB, adb)  │                      │ (mevcut) ring → DriftResampler       │
│ ConnectionManager             │                      │   → Gate/Limiter → cpal → VB-Cable   │
│   USB öncelikli, Wi-Fi yedek  │                      │                                      │
│ Discovery (NsdManager)        │◄──── mDNS ──────────│ Discovery (mdns-sd, _micdroid._tcp)    │
│ WifiLock LOW_LATENCY          │                      │ PairingStore (DPAPI)                 │
└───────────────────────────────┘                      └──────────────────────────────────────┘
```

**Tek kod yolu:** USB de aynı v2 paket formatını kullanır. Fark sadece taşımadadır:
USB'de paketler adb tünelindeki TCP üzerinden *uzunluk önekli* gider (kayıp yok → FEC
kapalı, PCM codec), Wi-Fi'da UDP datagram olarak gider (Opus + FEC).

---

## 4. Protokol v2

### 4.1 Kontrol kanalı (TCP, PC :5000)

USB'de `127.0.0.1:5000` (adb reverse), Wi-Fi'da `<pc-ip>:5000`. Çerçeve:
`u32 LE uzunluk` + UTF-8 JSON. Düşük frekanslı olduğu için JSON (hata ayıklaması kolay).

İlk 4 bayt geriye uyumluluk için ayırt edicidir: `PMIC` → v1 (bugünkü USB istemcisi),
`PMC2` → v2. PC bir süre ikisini de kabul eder.

```
Telefon → PC   PMC2
Telefon → PC   {"t":"hello","v":2,"device_id":"…","device_name":"POCO X6 Pro",
                "nonce_c":"<16B b64>","caps":{"codecs":["opus","pcm16"],"rates":[48000]}}
PC → Telefon   {"t":"challenge","pc_id":"…","pc_name":"BERKAYPC","nonce_s":"<16B b64>",
                "paired":true|false}
Telefon → PC   {"t":"auth","mac":"<HMAC-SHA256(K, transcript)>"}          (eşleşmişse)
PC → Telefon   {"t":"welcome","mac":"<HMAC-SHA256(K, transcript||'srv')>",
                "udp_port":5001,"session_id":<u32>,
                "config":{"codec":"opus","bitrate":96000,"fec":true,"frame_ms":10}}
```

- `transcript = "micdroid-v2" || device_id || pc_id || nonce_c || nonce_s`
- **Oturum anahtarı:** `k_audio = HKDF-SHA256(ikm=K, salt=nonce_c||nonce_s, info="micdroid audio v2")[0..16]`
- Karşılıklı kimlik doğrulama: telefon PC'nin `mac`'ini de doğrular (sahte PC'ye ses gitmez).
- Eşleşmemiş cihaz **sadece USB'den** (peer `127.0.0.1` ve adb tüneli aktifken) eşleştirme
  isteyebilir: `{"t":"pair_request"}` → PC `{"t":"pair","key":"<32B b64>","pc_id":…}`.
  Wi-Fi'dan gelen eşleşmemiş bağlantı reddedilir (QR yolu hariç, bkz. 4.4).

Oturum sırasında mesajlar:

| Mesaj | Yön | Sıklık | İçerik |
|---|---|---|---|
| `ping` / `pong` | PC → T → PC | 1 s | `t_pc` yankısı → RTT ve saat ofseti (NTP tarzı) |
| `report` | PC → T | 1 s | kayıp %, geç paket %, jitter p95, playout gecikmesi, PLC sayısı |
| `config` | PC → T | gerektiğinde | bitrate / FEC / redundancy güncellemesi (adaptasyon, §6.3) |
| `state` | T → PC | değişince | mute, kaynak modu, pil/ekran durumu (UI için) |
| `bye` | iki yön | kapanışta | temiz kapanış |

Kontrol TCP'si 3 s sessiz kalırsa oturum düşer; telefon 1 s sonra yeniden dener (bugünkü davranış).

### 4.2 Ses paketi (UDP, PC :5001 — veya USB'de TCP içinde uzunluk önekli)

```
Offset  Boyut  Alan            Not
0       1      version         2
1       1      type            1 = audio, 2 = keepalive
2       1      flags           bit0 = redundant frame var, bit1 = muted, bit2 = DTX
3       1      codec           0 = pcm16, 1 = opus
4       4      session_id      u32 LE (welcome'dan)
8       4      seq             u32 LE, her pakette +1
12      4      sample_index    u32 LE, ilk örneğin yakalama sayacındaki indeksi (48 kHz)
16      …      ciphertext      AES-128-GCM( payload )
…       16     tag             GCM tag
```

- **AAD** = ilk 16 bayt (başlık şifresiz ama değiştirilemez).
- **Nonce (12 B)** = `session_id (4) || seq (4) || 0x00000000` — her paket için benzersiz,
  ek bayt taşımaz. `seq` sarmadan önce (≈ 497 gün) yeni oturum açılır.
- **Payload:** `u16 len1 || frame1 [|| u16 len2 || frame2(seq-1)]` — redundancy açıksa
  önceki çerçevenin kopyası da taşınır (§6.2).
- Boyut: başlık 16 + Opus ~120 + tag 16 ≈ **152 B/paket**, 100 paket/s ≈ **122 kbit/s**
  (redundancy ile ≈ 220 kbit/s). Tek datagram, parçalanma yok.
- **Replay koruması:** PC 1024'lük kayan pencere (bitmap) tutar; tekrar veya çok eski
  `seq` sessizce atılır.
- **DSCP:** telefon UDP soketinde `setTrafficClass(0xB8)` (EF) → Wi-Fi'da WMM **Voice**
  erişim sınıfı: kalabalık ağda havaya daha önce çıkar.

### 4.3 Keşif (mDNS)

- PC: `_micdroid._tcp.local.` servisini duyurur; TXT: `id=<pc_id>`, `v=2`, `name=BERKAYPC`, `udp=5001`.
- Telefon: `NsdManager` ile arar, **eşleştiği `pc_id`'yi** bulunca bağlanır.
- Yedekler (sırayla): son bilinen IP'ler → kullanıcı tarafından girilmiş IP → (USB varsa) adb tüneli.
- PC'nin birden fazla ağ arabirimi varsa (VPN/Tailscale/Hyper-V) yalnızca özel LAN arabirimlerinden duyurulur.

### 4.4 Eşleştirme

1. **USB ile (birincil, sıfır arayüz):** Telefon USB'den bağlıyken eşleşme yoksa otomatik
   `pair_request`. PC 32 baytlık rastgele `K` üretir, ikisi de saklar. Kullanıcı hiçbir şey yapmaz.
2. **QR ile (ilk sürümde var):** PC penceresinde "Telefon eşle" → QR: `micdroid://pair?pc=<id>&h=<ip1,ip2>&p=5000&k=<K b64url>&exp=<unix>`.
   QR 2 dk geçerli, tek kullanımlık. Telefon CameraX + zxing-core ile okur (Play Services gerekmez).
- Saklama: PC'de `settings.json` içinde **Windows DPAPI** ile şifreli; telefonda Android
  Keystore'daki bir AES anahtarıyla şifrelenmiş `SharedPreferences`.
- Arayüz: PC'de "Eşleşmiş cihazlar" listesi (isim, son görülme, **Kaldır**). Telefonda "Eşleşmiş PC'ler".

---

## 5. Taşıma ve bağlantı yönetimi (telefon)

`ConnectionManager` durum makinesi:

```
IDLE ─Başlat→ PICK
PICK: USB tüneli cevap veriyor mu (127.0.0.1:5000, 300 ms)? ─evet→ USB
      değilse mDNS/son IP ile eşleşmiş PC bulundu mu? ─evet→ WIFI
      hiçbiri → SEARCHING (1 s'de bir tekrar)
USB/WIFI: oturum düşerse → PICK
WIFI + "USB'ye otomatik geç" açık + USB tüneli belirdi → yeni oturum USB'de
```

- **Geçiş anı:** yeni oturum = PC'de resampler sıfırlanır → ~30–60 ms'lik tek kısa boşluk.
  Kabul edilebilir; dikişsiz geçiş (iki akışı çaprazlama) gereksiz karmaşıklık.
- **Wi-Fi kilidi:** `WifiManager.createWifiLock(WIFI_MODE_FULL_LOW_LATENCY)` (API 29+),
  yalnızca WIFI durumunda tutulur. Ekran kapalıyken Wi-Fi çipinin güç tasarrufu
  (DTIM uyuması → 100–300 ms toplu gönderim) böylece engellenir — USB'de çözdüğümüz
  "ekran kapalı toplu okuma" sorununun ağ tarafındaki karşılığı.
- **Ağa bağlama:** soketler `ConnectivityManager` ile Wi-Fi `Network`'üne bağlanır
  (`network.bindSocket`), mobil veriye kaçmaz.
- Telefon tarafı gönderim: yakalama thread'i paketler, ayrı bir gönderim thread'i yok
  (UDP `send` bloklamaz); USB'de TCP yazımı bugünkü gibi.

---

## 6. Alıcı tarafı (PC)

### 6.1 Paket tamponu ve oynatma

Bugünkü zincir korunur, önüne **paket tabanlı oynatma tamponu** eklenir:

```
UDP recv → decrypt/verify → replay check → PacketBuffer (seq ile sıralı, en çok 64 paket)
                                              │
              (çekme tabanlı) Decoder thread: ring doluluğu hedefin altındaysa
                                              │ sıradaki seq var mı?
                       ┌──────────────────────┼─────────────────────────┐
                    var: decode           yok ama seq+1 var:          yok, bekleme süresi doldu:
                                          seq+1'in FEC'inden kurtar   Opus PLC (gizleme)
                                              │
                                   PCM → ring → DriftResampler → … → VB-Cable
```

- **Bekleme süresi:** eksik paket için en çok `max(10 ms, jitter_p95)` beklenir; sonra gizlenir.
  Geç gelen paket atılır (sayılır: "late").
- **Hedef gecikme:** bugünkü `effective_target_ms` mantığı genişler:
  `target = clamp(user_min, jitter_p95 × 1.2 + 10 ms, 200 ms)` — Wi-Fi varsayılan alt sınırı 40 ms.
  Kayıp/jitter düşükse kendiliğinden küçülür.
- **Sıra numarası atlaması** (telefon yeniden başladıysa / > 64 boşluk): tampon sıfırlanır.
- `sample_index` ile boşluk tespiti kesin; DTX açılırsa sessizlik süresi de buradan bilinir.

### 6.2 Kayıp telafisi katmanları

| Katman | Maliyet | Ne kurtarır |
|---|---|---|
| Opus PLC | 0 bant | Tek kayıp ~duyulmaz, ardışık 3+ kayıpta "metalik" iz |
| Opus in-band FEC (LBRR) | +%10–20 bit | Tek kayıplar neredeyse tam |
| Uygulama redundancy (önceki çerçeve kopyası) | +%100 bit | Tek kayıplar birebir; patlama kayıpta yardımcı |

Varsayılan: PLC + FEC açık, redundancy **adaptif** (aşağıda).

### 6.3 Adaptasyon (PC → telefon `config`)

PC her 1 s'de `report` gönderir; telefon kodlayıcıyı ayarlar:

| Son 5 s kayıp | Bitrate | FEC `packet_loss_perc` | Redundancy |
|---|---|---|---|
| < %0.5 | 96 kbit/s | 2 | kapalı |
| %0.5–3 | 80 kbit/s | 10 | kapalı |
| %3–8 | 64 kbit/s | 20 | açık |
| > %8 | 48 kbit/s | 30 | açık + UI uyarısı ("Ağ zayıf, 5 GHz önerilir") |

Histerezis: yukarı geçiş hemen, aşağı geçiş 10 s stabil kaldıktan sonra.
Tablonun hangi satırdan başlayacağı ve redundancy'nin zorunlu olup olmadığı seçili
gecikme ön ayarına bağlıdır (§6.5).

### 6.5 Gecikme ön ayarları (kullanıcı seçer)

PC penceresinde ve telefonda seçilebilir; PC'de saklanır, oturum başında `config` ile
telefona da iletilir. Hem USB hem Wi-Fi için geçerlidir (USB'de alt sınırlar daha düşüktür).

| Ön ayar | Jitter alt sınırı (Wi-Fi / USB) | Üst sınır | Eksik paket bekleme | Opus / FEC | Redundancy | Kime |
|---|---|---|---|---|---|---|
| **Düşük gecikme** | 20 ms / 10 ms | 80 ms | ≤ 5 ms | 96 kbit/s, FEC hafif | kapalı | 5 GHz, temiz ağ, oyun/yayın |
| **Dengeli** (varsayılan) | 40 ms / 20 ms | 150 ms | ≤ jitter p95 | §6.3 adaptif | adaptif | Çoğu durum |
| **Kararlı** | 80 ms / 30 ms | 300 ms | ≤ 2 × jitter p95 | 64–96 kbit/s, FEC %20+ | her zaman açık | 2.4 GHz, kalabalık ağ, uzak oda |
| **Özel** | kullanıcı (kaydırıcı) | kullanıcı | ≤ jitter p95 | kullanıcı (bitrate, FEC, redundancy) | kullanıcı | İnce ayar |

- Ön ayar değişimi anında uygulanır (oturum yenilenmez); hedef yükselirse tampon
  kısa bir süre dolarak, düşerse tek bir atlamayla yeni seviyeye geçer.
- Bugünkü "Jitter buffer target" kaydırıcısı **Özel** ön ayarına taşınır.
- UI her ön ayarın yanında **ölçülen** uçtan uca gecikmeyi gösterir (§6.4), seçim tahmine değil veriye dayanır.

### 6.4 Gecikme ölçümü

`ping/pong` ile RTT ve telefon↔PC saat ofseti hesaplanır (en düşük RTT'li örnekler alınır).
`sample_index` + ofset → yakalamadan VB-Cable'a **tahmini uçtan uca gecikme** arayüzde
gösterilir (bugünkü "Latency & diagnostics" bölümü).

---

## 7. Kodek

- **Opus**, 48 kHz mono, 10 ms çerçeve (480 örnek), `OPUS_APPLICATION_RESTRICTED_LOWDELAY`
  (algoritmik gecikme 2.5 ms), VBR, complexity 8, DTX kapalı (sürekli akış saat düzeltici için önemli).
- Telefon: **libopus NDK ile** (mevcut `aaudio_capture.c` yanındaki CMake projesine
  kaynak olarak eklenir; MediaCodec'in Opus kodlayıcısı FEC/complexity kontrolü vermez).
- PC: libopus bağlaması (Rust `opus`/`audiopus` ailesi; statik derleme — **Faz 3'te
  Windows MSVC derlemesi doğrulanacak**, gerekirse `cmake` ile libopus vendor edilir).
- USB'de varsayılan `pcm16` (bant sorunu yok, sıfır kalite kaybı); ayarlardan Opus seçilebilir.
- "Ham" kaynak modu + Wi-Fi: Opus 128 kbit/s'e çıkar (gürültü/oda sesi korunur).
- **Ham PCM Wi-Fi'da seçenek olarak kalır** (Ayarlar → Kodek: Otomatik / Opus / PCM):
  - Kayıp telafisi: önceki 10 ms'yi sönümleyerek tekrar (Opus PLC kadar iyi değil).
  - Redundancy açılabilir (~1.5 Mbit/s); "Kararlı" ön ayarında otomatik açık.
  - Kayıp %1'i aşarsa UI uyarısı: "Ağ kayıplı — Opus önerilir" (otomatik geçiş yapılmaz, seçim kullanıcıda).

---

## 8. Güvenlik özeti

| Tehdit | Önlem |
|---|---|
| Ağdaki biri sesi dinler | AES-128-GCM, oturum başına HKDF ile türetilmiş anahtar |
| Sahte telefon ses enjekte eder | Eşleşme anahtarı olmadan `auth` geçemez; UDP paketleri GCM tag'siz kabul edilmez |
| Kayıt-tekrar (replay) | Oturum nonce'ları + `seq` kayan pencere |
| Sahte PC (telefonun sesini çalmak) | Telefon PC'nin `welcome.mac`'ini doğrular |
| Eşleştirme sırasında araya girme | USB yolu fiziksel erişim ister; QR tek kullanımlık ve 2 dk geçerli |
| Anahtar sızıntısı (disk) | PC: DPAPI; telefon: Keystore ile şifreli |

Kripto kütüphaneleri: Rust `aes-gcm`, `hkdf`, `hmac`, `sha2`, `rand`; Android `javax.crypto`
(`AES/GCM/NoPadding`, donanım hızlandırmalı). Kendi kripto primitifimizi yazmıyoruz.

---

## 9. Platform gereksinimleri ve riskler

| Risk | Etki | Önlem / Doğrulama |
|---|---|---|
| **Android yerel ağ izni** (yeni Android sürümlerinde LAN erişimi izin isteyebilir; targetSdk 37) | Bağlantı sessizce başarısız | Faz 1'de doğrula; gerekiyorsa izin akışını "Başlat" öncesine ekle |
| Windows ağ profili "Ortak" | Gelen UDP/TCP engellenir | UI'da uyarı + "Özel yap" yönergesi; kurulumda güvenlik duvarı kuralı (yalnızca Özel profil) |
| Windows Güvenlik Duvarı | İlk açılışta istem | `install-desktop.bat`: `netsh advfirewall … profile=private program=…micdroid.exe` (UAC) |
| Misafir ağı / AP izolasyonu | Cihazlar birbirini göremez | Teşhis mesajı: "PC bulunamadı — aynı ağda mısınız, misafir ağı mı?" |
| Router mDNS'i engeller | Keşif başarısız | Son IP + manuel IP yedeği |
| PC de Wi-Fi'da | İki kablosuz atlama, gecikme ↑ | Öneri: PC kablolu; UI'da bağlantı türü bilgisi |
| 2.4 GHz kalabalık ağ | Jitter/kayıp ↑ | Adaptasyon (§6.3) + uyarı |
| HyperOS arka plan kısıtlaması | Ağ erişimi kesilir | Mevcut FGS + pil optimizasyonu muafiyeti; Faz 2'de ekran kapalı 30 dk testi |
| libopus Windows derlemesi | Faz 3 gecikir | Ham PCM yolu önce biter; Opus ayrı faz |

---

## 10. Dosya planı

### Masaüstü (`desktop-rust/src/`)

| Dosya | Durum | İçerik |
|---|---|---|
| `proto.rs` | yeni | v2 başlık/payload kodlama, kontrol mesajları (serde), birim testleri |
| `crypto.rs` | yeni | HKDF/HMAC/AES-GCM sarmalayıcı, replay penceresi |
| `pairing.rs` | yeni | Eşleşmiş cihazlar, DPAPI ile saklama, QR içeriği üretimi |
| `control.rs` | yeni | TCP :5000 kontrol sunucusu (v1/v2 ayrımı, auth, ping, report) |
| `udp.rs` | yeni | UDP :5001 alıcı thread'i |
| `playout.rs` | yeni | Paket tamponu, bekleme/gizleme kararı, istatistik (kayıp, geç, jitter p95) |
| `codec.rs` | yeni | `Decoder` trait: `Pcm16`, `Opus` (decode, FEC, PLC) |
| `discovery.rs` | yeni | `mdns-sd` ile duyuru |
| `server.rs` | değişir | v1 yolu korunur; ortak "akışa PCM yaz" kısmı `playout` ile paylaşılır |
| `resample.rs` | değişir | `effective_target_ms` jitter p95 tabanlı formüle genişler |
| `ui.rs` / `tray.rs` | değişir | Bağlantı türü, ağ kalitesi, eşleşmiş cihazlar, QR penceresi |
| `tools/` | yeni | `wifi_sender.py`: sahte telefon v2 (UDP), **kayıp/jitter/yeniden sıralama simülasyonu** |

Yeni crate'ler: `aes-gcm`, `hkdf`, `hmac`, `sha2`, `rand`, `mdns-sd`, `qrcode`, `base64`,
Opus bağlaması (Faz 3).

### Android (`android-kotlin/app/src/main/`)

| Dosya | Durum | İçerik |
|---|---|---|
| `…/net/Protocol2.kt` | yeni | v2 başlık, payload, kontrol mesajları (org.json) |
| `…/net/Crypto.kt` | yeni | HKDF/HMAC/AES-GCM (javax.crypto) |
| `…/net/ControlClient.kt` | yeni | Kontrol TCP, auth, ping/pong, report → encoder config |
| `…/net/UdpTransport.kt` / `TcpTransport.kt` | yeni | `Transport` arayüzü; DSCP EF; `network.bindSocket` |
| `…/net/ConnectionManager.kt` | yeni | §5 durum makinesi, Wi-Fi kilidi |
| `…/net/Discovery.kt` | yeni | NsdManager ile `_micdroid._tcp` |
| `…/pairing/PairingStore.kt` | yeni | Keystore ile şifreli saklama |
| `…/pairing/QrScanActivity.kt` | yeni | CameraX + zxing-core |
| `…/codec/OpusEncoder.kt` + `cpp/opus_jni.c` | yeni | libopus JNI |
| `AudioStreamer.kt` | değişir | Socket mantığı `ConnectionManager`'a taşınır; yakalama döngüsü aynı |
| `MainActivity.kt` | değişir | Bağlantı modu (Otomatik/USB/Wi-Fi), bulunan/eşleşmiş PC'ler, ağ kalitesi |
| `AndroidManifest.xml` | değişir | `ACCESS_WIFI_STATE`, `CHANGE_WIFI_STATE`, `ACCESS_NETWORK_STATE`, `CAMERA` (QR), gerekirse yerel ağ izni |

---

## 11. Uygulama fazları

Her faz kendi başına çalışır durumda biter, test edilir ve push'lanır.

### Faz 0 — Ölçüm temeli (½ gün)
- `tools/wifi_sender.py`: v2 paketleri + ağ bozucu (kayıp %, jitter dağılımı, yeniden sıralama, patlama kaybı).
- `tools/analyze_wav.py`'ye gecikme ölçümü: PC'den periyodik "tık" + telefondan geri kayıt yerine,
  `sample_index` + saat ofseti ile yazılımsal ölçüm.
- **Kabul:** Simülatör ile 0/1/5 % kayıp senaryoları tekrarlanabilir şekilde üretilebiliyor.

### Faz 1 — Protokol v2 + UDP + ham PCM (1.5 gün)
- `proto.rs`, `udp.rs`, `playout.rs` (PLC = önceki çerçeveyi sönümleyerek tekrar), `control.rs` (henüz kriptosuz, sabit oturum).
- Gecikme ön ayarları (§6.5) ve Kodek seçimi (PCM yolu) bu fazda eklenir; Opus seçenekleri Faz 3'te dolar.
- Android: `Protocol2`, `UdpTransport`, `ControlClient`, manuel IP alanı (geçici).
- Yerel ağ izni ve Windows güvenlik duvarı davranışını **doğrula**.
- **Kabul:** Manuel IP ile Wi-Fi'da ses geliyor; simülatörde %1 kayıpta kesinti yok, takılma yok; USB v1 bozulmadı.

### Faz 2 — Wi-Fi kilidi + ekran kapalı + gecikme ölçümü (1 gün)
- `WifiLock LOW_LATENCY`, DSCP EF, `bindSocket`; ping/pong, saat ofseti, UI'da gecikme.
- **Kabul:** Ekran kapalı 30 dk, 5 GHz: paket arası max boşluk < 40 ms (p99), duyulur kesinti yok; medyan gecikme ölçülüp rapora yazıldı.

### Faz 3 — Opus + FEC + adaptasyon (2 gün)
- libopus: Android NDK + PC Rust bağlaması; `codec.rs`, `OpusEncoder.kt`.
- FEC kurtarma yolu, redundancy, `report`/`config` adaptasyonu.
- **Kabul:** Simülatörde %5 rastgele kayıpta PLC olayı ≤ %0.5, %10 kayıpta anlaşılır konuşma; bant 96 kbit/s'te ~122 kbit/s.

### Faz 4 — Güvenlik + eşleştirme + keşif (2 gün)
- `crypto.rs`/`Crypto.kt`, karşılıklı auth, replay penceresi; USB ile otomatik eşleştirme; DPAPI/Keystore saklama.
- mDNS duyuru/keşif; son IP yedeği; QR eşleştirme.
- **Kabul:** Eşleşmemiş cihaz Wi-Fi'dan reddediliyor; değiştirilmiş/tekrarlanmış paketler atılıyor (birim + simülatör testi);
  telefon "Başlat" → PC'yi IP girmeden buluyor.

### Faz 5 — USB/Wi-Fi birleşimi + arayüz (1 gün)
- `ConnectionManager` durum makinesi, USB'de de v2 (TCP içinde uzunluk önekli), USB'ye otomatik geçiş.
- PC: bağlantı türü, ağ kalitesi, eşleşmiş cihazlar, tepsi ipucunda "Wi-Fi"/"USB". Telefon: mod seçimi, PC listesi, ağ uyarıları.
- v1 desteği bir sürüm daha korunur, sonra kaldırılır.
- **Kabul:** Kablo tak/çıkar sırasında otomatik geçiş, tek kısa (< 100 ms) boşluk; USB gecikmesi v1 ile aynı.

### Faz 6 — Sertleştirme (1 gün)
- Uzun süre testi (2 saat, ekran kapalı), ağ değişimi (Wi-Fi kapat/aç, farklı AP), PC uyku/uyanma.
- Pil ölçümü: 1 saat aktarım, ekran kapalı, Wi-Fi vs USB.
- README ve `PROTOCOL.md` v2 güncellemesi.
- **Kabul:** §1'deki H1–H6 ölçütleri raporlandı.

**Toplam tahmin:** ~9–10 iş günü (ajan zamanı; telefonla yapılan testler hariç).

---

## 12. Test stratejisi

| Seviye | Ne | Nasıl |
|---|---|---|
| Birim (Rust) | Başlık kodlama, replay penceresi, GCM tur testi, playout karar mantığı, adaptasyon tablosu | `cargo test` |
| Birim (Kotlin) | Paket/kontrol mesajı biçimi, HKDF test vektörleri (Rust ile **çapraz** aynı vektörler) | `gradlew testDebugUnitTest` |
| Bileşen | PC + `wifi_sender.py` (kayıp/jitter senaryoları) → CABLE Output kaydı → `analyze_wav.py` | otomatik script |
| Cihaz | Gerçek telefon, ekran açık/kapalı, 2.4/5 GHz, `cmd power sleep` ile ekran kontrolü | `adb` + loglar (`stats …`) |
| Güvenlik | Değiştirilmiş başlık, yanlış anahtar, tekrar paket, eşleşmemiş cihaz | simülatörde negatif testler |

---

## 13. Kararlar (onaylandı)

1. **Gecikme:** Seçilebilir ön ayarlar — Düşük gecikme / Dengeli (varsayılan) / Kararlı / Özel (§6.5).
2. **QR eşleştirme:** İlk sürümde var (Faz 4); USB ile otomatik eşleştirme de var.
3. **Ham PCM:** Wi-Fi'da seçenek olarak kalır; varsayılan kodek Wi-Fi'da Opus, USB'de PCM (§7).

## 14. Uygulama durumu

### Faz 0 ve Faz 1 (tamamlandı, telefonla test edildi)

- PC: `proto.rs`, `net.rs`, `playout.rs`, `latency.rs`, `pipeline.rs`; TCP 5000 v1/v2 ayrımı,
  UDP 5001, "Allow Wi-Fi connections" (varsayılan kapalı; kapalıyken yalnızca 127.0.0.1 dinlenir),
  gecikme ön ayarları, Wi-Fi tanılama satırları.
- Telefon: Bağlantı seçimi (USB / Wi-Fi) + PC adresi alanı, `WifiLink` (kontrol + UDP),
  DSCP EF, Wi-Fi ağına bağlı soketler, `WIFI_MODE_FULL_LOW_LATENCY` kilidi, `ACCESS_LOCAL_NETWORK`
  (Android 17+), PC raporunun ekranda gösterimi. Bağlantı ayrı thread'de kurulur.
- Araçlar: `tools/wifi_sender.py` (kayıp, patlama kaybı, jitter, takılma, kopya, saat kayması),
  `tools/analyze_wav.py --tone`.
- Wi-Fi'da ilk sürüm henüz kriptosuz (Faz 4). Bu yüzden ağ dinleme isteğe bağlı ve v1 yalnızca
  127.0.0.1'den kabul ediliyor.

### Plandan sapmalar (ölçümlere dayanarak)

1. **Gizleme kararı zamanlayıcıyla değil, çıkış callback'ine göre veriliyor.** Sabit bekleme
   süresi (§6.1) jitter'da gereksiz gizleme yaptı. Ring doluluğuna bakmak da yanlış alarm verdi
   (doluluk her callback'te ~22 ms testere dişi çiziyor). Son hâli: ses thread'i son callback
   zamanını ve periyodunu yayınlıyor; oturum bir sonraki callback'ten ~2 ms önce uyanıp, o
   callback'in ihtiyacı karşılanmayacaksa gizliyor. Oturum boyunca Windows zamanlayıcı
   çözünürlüğü 1 ms'ye çekiliyor (`timeBeginPeriod`).
2. **Takılmada "esnetme".** Eksik paketten sonra yeni paket gelmemişse (takılma), gizleme
   eklenip pakete beklemeye devam ediliyor; gelen paketler çalınıyor ve tampon takılma kadar
   büyüyor. Hedef yükseldiğinde tamponun gerçekten büyümesinin tek hızlı yolu bu
   (±%0.5 sürüklenme düzeltmesi 100 ms'yi ~20 sn'de doldururdu).
3. **Hedef yüzdeliği ön ayara bağlı:** Düşük gecikme p95, Dengeli/Özel p99, Kararlı maksimum.
   Nadir takılmalar p95'in altında kalıyordu. Faz 2'den sonra: tek başına bir takılma
   (p95 + 20 ms'den geç gelen paket dizisi) hedefe katılmıyor, esnetmeye bırakılıyor; son 60 sn'de
   3+ takılma varsa katılıyor. Kararlı her takılmayı karşılamaya devam ediyor.
4. **Wi-Fi tabanı:** hedef en az "en büyük çıkış callback'i + 20 ms". VB-Cable geç kalan
   callback'te 1056 örnek (22 ms) çekiyor, yani bu PC'de taban ~42 ms. "Düşük gecikme" bu
   yüzden burada Dengeli ile aynı yerden başlıyor.
5. **USB ön ayarları 15 / 30 / 60 ms** (plandaki 10 / 20 / 30 yerine); 30 ms USB'de ölçülmüş
   güvenli değer.

### Loopback ölçümleri (`wifi_sender.py` -> PC, CABLE Output kaydı, `analyze_wav.py --tone`)

| Senaryo | Ön ayar | Etkilenen 10 ms blok | En uzun |
|---|---|---|---|
| Temiz | Dengeli | %0.05-0.3 | 10-40 ms |
| %2 rastgele kayıp | Dengeli | %2.4 (kaybın kendisi) | 40 ms |
| %2 rastgele kayıp | Kararlı (redundancy) | %0.26 (46 kaybın 45'i kurtarıldı) | 40 ms |
| 0-40 ms jitter | Dengeli | %0.2-0.3, 0 gizleme | 40 ms |
| %2.5 patlama kaybı + 5 sn'de bir 150 ms takılma | Dengeli | %3.7 (ilk sürüm %16) | 130 ms |
| aynı | Kararlı | %2.5 | 100 ms |
| USB v1 regresyon (300 ppm sürüklenme) | - | %0.09 | 10 ms |

### Telefonla ilk Wi-Fi testi (POCO X6 Pro 2.4 GHz -> router -> PC Wi-Fi, Dengeli)

- Ağ profili "Ortak" olmasına rağmen bağlantı engellenmedi.
- 60 sn ekran açık + 90 sn ekran kapalı: kayıp 0, toplam ~0.2 sn esnetme (takılma), telefon
  tarafında okuma boşluğu en fazla 22 ms, xrun 0.
- Bu ağda p99 gecikme dalgalanması 10-100 ms arasında değişiyor; tampon buna göre 33-170 ms.
- Düzeltme: hedef hızlı düştüğünde tampon tek seferde kırpılıyordu (duyulur atlama). Ölçülen
  dalgalanma artık saniyede en fazla 3 ms düşüyor; tampon sürüklenme düzeltmesiyle
  atlamasız küçülüyor (111 -> 33 ms, ~60 sn).

### Faz 2: ölçüm (uygulandı; kabul testi bekliyor)

Wi-Fi kilidi, DSCP EF ve `bindSocket` Faz 1'de gelmişti. Bu fazda eklenenler:

- **Saat ofseti:** `pong` artık telefon saatini (`t_ph`) ve bir yakalama çapası
  (`cap_s`, `cap_t`) taşıyor. PC son 16 pong'dan en düşük RTT'li olanla ofseti
  hesaplıyor (`measure.rs`). Telefonda çapa, son iki saniyedeki en erken okuma
  tahmini (okuma geç kalabilir, erken olamaz). Mikrofonun donanım yolu dahil değil.
- **Uçtan uca gecikme (tahmin):** tek yön gecikme medyanı (yakalama -> PC'ye varış,
  10 ms çerçeve dahil) + ring tamponu + çıkış periyodu × 1.5. VB-Cable'ın kendi
  tamponu dahil değil. PC arayüzünde "Latency (estimate)", telefonda durum kartında.
- **Paket arası boşluk:** oturum boyu 1 ms'lik histogram; her 60 sn'de ve oturum
  sonunda logda p99 / max / 40 ms üstü sayısı ve tek yön gecikme yüzdelikleri
  (`%LOCALAPPDATA%\micdroid\micdroid.log`, "wifi so far" / "wifi session").
  Arayüzde son 10 sn'nin en uzun boşluğu. `RUST_LOG=micdroid::net=debug` ile her
  40 ms üstü boşluk, son ping'e göre zamanıyla loglanır.
- Eski telefon uygulaması (alanlar yok) çalışmaya devam eder; gecikme "unknown" görünür.

Loopback (`wifi_sender.py --jitter 20 --loss 1`): tek yön medyan 24 ms, p99 31 ms,
en uzun boşluk 31 ms, tahmini uçtan uca 69 ms.

Telefonla ilk ölçüm (POCO X6 Pro, 2.4 GHz kanal 12, ekran açık, Dengeli; PC Wi-Fi):

- Tek yön gecikme medyanı **16 ms**, p95 57 ms, p99 97 ms; paket boşluğu p99 34 ms, max 99 ms.
- **Saniyede tam bir kez ~90 ms boşluk** var (60 sn'de 59). Telefon tarafı temiz
  (okuma boşluğu ≤ 17 ms, gönderim ≤ 6 ms), yani boşluk Wi-Fi yolunda. Fazı ping'e
  bağlı değil: oturum yeniden başlayınca ping'den 452 ms sonradan 864 ms sonraya
  kaydı. Yani kaynak bizim kontrol trafiğimiz değil; adaylar telefonda 2.4 GHz
  radyo paylaşımı (Bluetooth kapalı ama BLE taraması açık), güç tasarrufu ya da
  router/PC sürücüsü. Tampon bunu karşılıyor (kayıp 0), ama gecikmeyi ~90 ms yukarı itiyor.
- Aynı router'ın 5 GHz ağı (`Zyxel_35A1_5G`, 5200 MHz) telefonun menzilinde; kabul
  testi plana göre orada yapılmalı.

### Faz 2 kabul testi (5 GHz, 18 Aralık 2026)

Düzen: POCO X6 Pro `Zyxel_35A1_5G` (5200 MHz, 11ac, RSSI -62) -> router -> PC Wi-Fi (RZ616),
Dengeli ön ayar. Log özetleri dakikada bir (`wifi so far`), telefon istatistikleri 5 sn'de bir.

**Test 2 (22:01-22:32, asıl test).** Ekran 21 dk kapalı, ~10 dk açık kaldı (22:12-22:21 arası
biri telefonu kullandı ya da bildirim uyandırdı); yani 30 dk kesintisiz ekran kapalı koşulu sağlanmadı.

| Ölçüt | Sonuç (test aralığı) | Hedef |
|---|---|---|
| Paket boşluğu p99 | 14 ms | < 40 ms ✓ |
| 40 ms üstü boşluk | 6 (30 dk) | - |
| Tek yön gecikme | medyan 16, p95 18, p99 20 ms | - |
| Gizlenen çerçeve | 34 / 180 030 (%0.02) | PLC < %0.5 ✓ |
| Çıkış underrun | 0 | 0 ✓ |
| Uçtan uca tahmin | medyan 63 ms; p95 126 ms (oturum boyu) | medyan ≤ 70 ✓, p95 ≤ 100 ✗ |
| Telefon, ekran kapalı | kayıp 0, xrun 0, okuma boşluğu en fazla 32 ms | - |

**Test 1 (21:02-21:37).** Ekran çoğunlukla açıktı, logcat tamponu veri kaybetti; ağ sonuçları
aynı düzeyde (boşluk p99 14 ms, PLC %0.07) ama 21:27-21:28'de 3 çıkış underrun'ı oldu (nedeni loglanmadı).

Bulgular:

- **2.4 GHz'deki saniyede bir ~90 ms boşluk 5 GHz'de yok.** Kaynak 2.4 GHz tarafında
  (en olası aday: telefonda radyo paylaşımı).
- **5 GHz'de de birkaç dakikada bir ~100 ms takılma var** (her seferinde ~3 boşluk > 40 ms,
  ~9 gizlenen çerçeve). Esnetme bunu kesintisiz karşılıyor, ama 90 ms'lik gizleme kısa bir
  bozulma olarak duyulabilir; "duyulur kesinti yok" kulakla doğrulanmadı.
- **p95 gecikmeyi takılma sonrası hedef yükselmesi bozuyor:** Dengeli son 10 sn'nin p99'unu
  kullandığı için tek bir takılma hedefi ~135 ms'ye çıkarıyor; hedef 3 ms/sn düştüğü için
  her takılma ~40 sn yüksek gecikme bırakıyor. Medyan 63 ms'de kalıyor.
- Önerilen ayar sonradan yapıldı, bkz. aşağıdaki "Takılma ayarı".

### Takılma ayarı ve gerçek neden (18 Aralık 2026)

- `JitterEstimator` takılmaları olay olarak sayıyor. Tek takılma hedefi yükseltmiyor, 60 sn'de
  3+ takılma yükseltiyor (`latency::cover_isolated_stalls`, Kararlı hariç). Özet logda
  "stalls in the last minute".
- Loopback, 30 sn'de bir 150 ms takılma: eski hedef 82 ms / gecikme 72 ms'ye kadar; yeni hedef
  42 ms, gecikme sabit 57 ms; gizlenen çerçeve ikisinde de 44. Saniyede bir 100 ms takılmada
  ikisi de hedefi ~125-130 ms'ye çıkarıyor.
- **Telefonda (5 GHz, ekran kapalı 11 dk) p95 düzelmedi (~150 ms):** takılmalar tek değil,
  ~2 dakikada bir **13 boşlukluk kümeler** hâlinde geliyor. Telefon logunda her küme Google
  Play Hizmetleri'nin konum için yaptığı Wi-Fi taramasıyla (`NetworkLocationScanner`, ~2.6 sn,
  23:12:31, 23:14:33, 23:16:36, 23:18:39) çakışıyor: radyo kanalları tek tek geziyor.
  Küme sırasında tamponu büyütmek doğru (tarama başına ~12 gizlenen çerçeve; büyütmeden ~117
  olurdu), ama sonrasında tampon sürüklenme düzeltmesi hızında (~5 ms/sn) boşaldığı için
  her tarama ~40 sn yüksek gecikme bırakıyor. Bu ölçümde: medyan 63-67 ms, gizleme %0.11,
  underrun 0, telefon tarafında kayıp/xrun 0.
- Uygulama bu taramayı engelleyemiyor (düşük gecikme Wi-Fi kilidi açıkken de oluyor).
  Seçenekler: telefonda Google Konum Doğruluğu / Wi-Fi taramayı kapatıp tekrar ölçmek;
  ya da tarama sonrası tamponu daha hızlı boşaltmak (sessiz kısımlarda kısaltma, Faz 3+ işi).

### Tarama kümelerine karşı uygulama tarafı çözüm (19 Aralık 2026)

Kullanıcı kararı: telefonda Google Konum Doğruluğu / Wi-Fi taraması kapatılmayacak; uygulama
bu kümelerle kendisi başa çıkmalı.

- **Sessiz çerçeve boşaltma (`drain.rs`):** tampon hedef + 10 ms'nin üstündeyken sessiz 10 ms
  çerçeveler (oda gürültüsünün en fazla 2 katı ve -40 dBFS altı) 1 ms çapraz geçişle atılıyor.
  Konuşma/müzik kesilmiyor; sürekli seste yalnızca sürüklenme düzeltmesi boşaltıyor.
  Küme sürerken (son 3 sn'de takılma) boşaltma yapılmıyor: esnetmenin büyüttüğü tampon
  kümenin sonraki takılmasını karşılıyor (yoksa gizleme ~3 kat arttı).
- **Kümenin bittiğini algılama:** son 3 sn'de takılma yoksa takılmış paketler hedefe katılmıyor.
- **Hızlı hedef düşüşü:** sabit 3 ms/sn yerine hedef, tamponun takip edebileceği kadar
  (tampon ≤ 2.5 × hedef, aşırı dolma sınırının altında) düşüyor.
- Gürültü tabanı -70 dBFS altına inmiyor (sönen gizleme çerçeveleri tabanı sıfıra çekip
  boşaltmayı ~25 sn kilitliyordu; loopback'te bulundu).
- `wifi_sender.py --spike-count N --spike-spacing MS`: tarama benzeri küme.

Loopback (40 sn'de bir 13 × 100 ms küme, 2 dk): eski sürüm medyan 125 ms, 80 ms üstünde
82/120 sn; yeni sürüm sessiz sinyalde medyan 59 ms, 80 ms üstünde 16/120 sn, gizleme aynı
(~50 çerçeve). Yüksek sürekli tonda (sessiz an yok) medyan 74 ms, 50/120 sn.

Telefon (5 GHz, 11 dk, çoğunlukla ekran kapalı): uçtan uca **medyan 67 ms, p95 78 ms, en fazla
97 ms** (önce p95 ~150 ms); gizleme %0.05, 1 tarama kümesi (35 takılma) 97 ms'yi aşmadan atlatıldı.
Son 2 dakikada 20 çıkış underrun'ı oldu; zamanı PC'de 41 sn'lik bir derlemeyle örtüşüyor
(CPU yükü). Derlemesiz tekrar ölçümle doğrulanacak.

Arayüz: telefon durum kartında Wi-Fi bandı (5 GHz yeşil, 2.4 GHz amber + uyarı) ve
gecikme / tampon / kayıp / gidiş-dönüş ızgarası; PC durumunda "Wi-Fi 5 GHz" ve 2.4 GHz uyarısı
(telefon `pong`'da `f_mhz` gönderiyor).

Tekrar ölçüm (derleme yokken, 10 dk, ekran kapalı): **yeni çıkış underrun'ı 0**; önceki 20 underrun
PC'deki derlemenin CPU yükündendi. Bu sefer tarama kümesi 2 dk'da bir geldi ve boşluklar 188 ms'ye
çıktı: medyan 64 ms, p95 138 ms, gizleme %0.08. p95 tarama sıklığına bağlı; küme sırasında tamponun
büyümesi bilinçli (yoksa gizleme artıyor).

### Faz 4: güvenlik, eşleştirme, keşif (19 Aralık 2026)

- **Eşleştirme USB ile, sıfır arayüz:** telefon Wi-Fi'da `not_paired` reddi alırsa (veya USB modunda
  hiç eşleşmesi yoksa) adb tünelinden `pair_request` gönderir; PC yalnızca loopback'ten gelen isteği
  kabul eder, 32 baytlık anahtar üretir. PC'de DPAPI ile `pairings.json`'da (plan: `settings.json`;
  ayrı dosya, çünkü ayarlar sık yazılıyor), telefonda Android Keystore AES anahtarıyla şifreli.
- **Karşılıklı doğrulama + şifreleme** §4.1'deki gibi (HMAC-SHA256 transcript, HKDF oturum anahtarı,
  AES-128-GCM, başlık AAD, nonce = session_id||seq). Yansıtma olmasın diye MAC'lerde `cli`/`srv`
  etiketi. 64 paketlik tekrar penceresi, yalnızca doğrulanmış paketler pencereyi ilerletir.
- Eşleştirmeden sonraki kontrol mesajları (ping/report) doğrulanmıyor: sahte ping/report
  enjekte edilebilir ama ses enjekte edilemez, okunamaz, tekrarlanamaz. Bilinçli sınır.
- **Keşif (plandan sapma):** mDNS yerine UDP 5001'e `PMD2` yayını; PC `pc_id`/`pc_name` ile
  yanıtlıyor. Sebep: güvenlik duvarında zaten açık port, yeni bağımlılık yok, Xiaomi NsdManager
  sorunlarından kaçınma. Wi-Fi yayınları onaysız/tekrarsız gittiği için yanıt yoksa alt ağa unicast
  tarama (en fazla 1024 adres). Adres boşsa keşif; kayıtlı adres yanıt vermezse keşif ve bulunan
  adres kaydediliyor (plandaki "son bilinen IP" yedeği).
- **QR eşleştirme yapılmadı** (kamera + zxing gerektiriyor; USB ile eşleştirme yeterli görüldü).
- PC arayüzü: "Paired phones" listesi (son görülme, **Remove**). Telefon: eşleşmemiş/PC bulunamadı
  hataları (EN/TR), adres alanı "boş bırak, otomatik bulunur".

Kabul:
- Eşleşmemiş cihaz reddediliyor: `wifi_sender.py --no-pair` -> `reject` `not_paired`. ✓
- Değiştirilmiş/tekrarlanmış paketler atılıyor: birim testleri (GCM bit çevirme, başlık, seq, başka
  oturum anahtarı; tekrar penceresi) + simülatör `--tamper 10 --replay 10 --duplicate 10`:
  1500 paket, 435 sahte/tekrar paket atıldı (~450 beklenen), ses kaybı %0. ✓
- Telefon "Başlat" -> PC'yi IP girmeden buluyor: boş adres ve yanlış adres (192.168.1.250/.251)
  denemelerinin hepsinde `BERKAYPC@192.168.1.118` bulundu ve bağlandı. Bir denemede iki tur yayın da
  yanıtsız kaldı; unicast tarama bu yüzden eklendi. ✓
- Gerçek telefon: kurulumdan sonra ilk Başlat'ta `not_paired` -> USB ile eşleşme (130 ms) ->
  şifreli oturum. PC ve telefon aynı Python test vektörlerini geçiyor (`known_answers`, `CryptoTest`).

### Faz 5: USB/Wi-Fi otomatik geçiş (19 Aralık 2026)

- Telefonda üçüncü bağlantı modu **Otomatik** (yeni kurulumlarda varsayılan): adb tüneli yanıt
  veriyorsa USB, vermiyorsa Wi-Fi. Wi-Fi'dayken 3 sn'de bir tünel yoklanıyor; bağlanırsa önce yeni
  bağlantı kuruluyor, sonra Wi-Fi kapatılıyor (PC zaten yeni bağlantıya devrediyor).
- Kablo çıkınca `android.hardware.usb.action.USB_STATE` (connected=false) ile USB bağlantısı hemen
  kapatılıyor; yoksa ölü bağlantı ancak bir yazma hata verince fark ediliyordu.
- Wi-Fi denemeleri art arda başarısızsa 1/2/4/8 sn geri çekilme (keşif taraması her saniye
  tekrarlanmasın); USB her saniye denenmeye devam.
- Arayüz: durum kartında etkin bağlantı ("USB" ya da bant), Otomatik açıklaması, moda göre ipuçları;
  Wi-Fi kilidi yalnızca gerçekten Wi-Fi kullanılırken.
- **Plandan sapma:** USB v1'de kaldı (plan: USB'de de v2). v1 USB'de sorunsuz; geçiş PC'nin
  bağlantı devri ile çalışıyor, ek fayda için risk almaya değmedi.

Kabul (telefonda, `adb kill-server` ile kablo çıkarma/takma benzetimi):
- Wi-Fi -> USB: tünel geri gelince ~1 sn içinde USB'ye geçti; PC'de Wi-Fi oturumu biter bitmez USB
  bağlandı (aynı saniye). ✓
- USB -> Wi-Fi: bağlantı kopukluğu fark edildikten 165 ms sonra Wi-Fi'da. Benzetimde kopukluk 3.5 sn
  geç fark edildi (kablo takılı kaldığı için adbd zaman aşımını bekliyor); gerçek çıkarmada
  `USB_STATE` hemen tetiklenmeli, **gerçek kablo çıkarma testi yapılamadı** (uzaktan). Plandaki
  "< 100 ms boşluk" ölçütü bu yüzden doğrulanmadı.

### Faz 3 (Opus + FEC) ertelendi (19 Aralık 2026)

Ölçümlere göre şimdilik gerekmiyor; bilinçli olarak sonraya bırakıldı:
- 5 GHz'de paket kaybı %0 (Faz 2 ve sonraki tüm telefon testleri); FEC'in kurtaracağı kayıp yok.
  Takılmalar kayıp değil gecikme (tarama kümeleri) ve onları FEC değil tampon karşılıyor.
- Ham PCM 768 kbit/s; ev ağında önemsiz. Opus kodek gecikmesi (~5-7 ms) ve kalite kaybı ekler.
- Kayıplı ağ için zaten "Kararlı" ön ayarındaki yedekli paket (redundancy) var.
- Maliyet: iki tarafta libopus (PC'de C derlemesi, telefonda MediaCodec/NDK), yeni test yükü.
Yeniden değerlendirme ölçütü: 5 GHz'de kalıcı > %1 kayıp ya da mobil erişim noktası/yoğun 2.4 GHz kullanımı.

### Faz 6: sertleştirme, kısa testler (19 Aralık 2026)

- **PC CPU hatası bulundu ve düzeltildi:** oturum döngüsü karar noktasından (çıkış geri çağrısından
  2 ms önce) geri çağrı gelene kadar `recv_timeout(0)` ile boşa dönüyordu: bir çekirdeğin %12.45'i.
  Artık her geri çağrı için tek karar; sonraki uyanma bir periyot sonra. Sonuç **%0.62**.
  Loopback küme testinde (13 x 100 ms, 40 sn'de bir, 2 dk) önceki sonuçla aynı: medyan 74 ms,
  underrun 0.
- PC penceresinde **Remove** artık süren oturumu da 1 sn içinde kapatıyor (`reject` `not_paired`);
  telefon kablo takılıysa yeniden eşleşir (kablo = güvenilen cihaz). Uçtan uca denenmedi.
- Keşif yanıtı yalnızca özel/link-local/loopback adreslere (yansıtıcı olmasın).
- Telefon: USB'ye her başarılı bağlantıdan sonra Wi-Fi geri çekilmesi sıfırlanıyor; kaydırırken
  içerik durum çubuğunun altına girmiyor (öykünücüde EN/TR ekran görüntüsüyle doğrulandı).

Ölçümler:
- **20 dk ekran kapalı, 5 GHz, şifreli:** medyan 62 ms, **p95 69 ms**, en uzun paket boşluğu 38 ms,
  gizleme %0.01, underrun 0, telefonda kayıp/xrun 0. Bu sürede tarama kümesi gelmedi.
- **PC uygulaması yeniden başlatıldı:** telefon PC açıldıktan 1.3 sn sonra (keşifle) yeniden bağlandı.
- **CPU (H6):** telefon USB %6.7, Wi-Fi %9.0 (tek çekirdek, ekran kapalı) -> Wi-Fi'ın ek yükü
  **%2.3** (< %3 ✓). PC %0.62 (< %1 ✓). Taban yükün çoğu AAudio düşük gecikme yakalama yolu.
- Yapılmadı: 2 saatlik test (kısa tutuldu), Wi-Fi kapat/aç (telefonda kayıtlı 2.4 GHz ağ var,
  PIN yüzünden uzaktan düzeltilemezdi), PC uyku/uyanma, pil ölçümü (telefon kabloyla şarj oluyordu),
  gerçek kablo çıkarma.

H1-H6 durumu: H1 kısmen (20 dk ekran kapalı kesintisiz, gizleme %0.01; tarama kümeli koşularda
gizleme %0.08-0.18; kesintisiz 30 dk ekran kapalı koşu henüz yapılmadı), H2 ✓ tarama yokken (p95 69 ms), tarama kümeleri 2 dk'da bir gelirse p95 ~140 ms,
H3 ✓ (USB ile otomatik eşleşme, IP'siz bulma), H4 ✓ (eşleşmesiz red, AES-GCM, tekrar penceresi),
H5 ✓ (USB yolu değişmedi, v1), H6 ✓ (yukarıda).

Kısa ek koşu (7 dk, ekran kapalı, Faz 6 sürümü): medyan 62 ms, p95 70 ms, en uzun boşluk 38 ms,
gizleme %0.02. Sayaçtaki 8 underrun uygulama açılışından beri (öykünücü çalışırken dahil); bu koşuya
ait olup olmadığı ayrılamadı. 30 dk koşusu kullanıcı isteğiyle kesildi.

### Kaynak kullanımı (19 Aralık 2026, release APK, ekran kapalı)

| Durum | Telefon CPU (tek çekirdek) | Telefon PSS | PC micdroid.exe | PC adb |
|---|---|---|---|---|
| Durdurulmuş | 0 | ~40-50 MB (önbellekte) | ~0.1 % | ~0 |
| USB akış | 2.8 % | ~39 MB | 0.36 % | 0.9 % (adb sunucusu sesi taşıyor) |
| Wi-Fi akış | 7.9 % | ~43 MB | 0.47 % | 0 |

- Debug APK aynı işte iki kat CPU harcıyordu (USB 7.4 %, Wi-Fi 14 %): debuggable uygulamada ART
  yorumlayıcıya düşüyor. Günlük kullanım için release APK (README güncellendi).
- PC adb takibi 2 sn'de bir iki adb süreci başlatıyordu: ~2.7 % tek çekirdek, micdroid.exe'nin 5 katı.
  Artık tek uzun ömürlü `adb track-devices`; tünel değişiklikte ve 30 sn'de bir kontrol ediliyor.
  adb sunucusu öldürülünce tünel ~6 sn'de geri geldi.
- Wi-Fi'ın USB'ye göre ek ~5 %'inin çoğu her 10 ms'lik paketteki `sendto` (çekirdek/sürücü); azaltmak
  için paketleri büyütmek gecikme ekler, yapılmadı. Durdurulunca wakelock, servis, iş parçacığı yok.

## 15. Bekleme (standby)

- **PC tetikleyicisi:** `listeners.rs` her saniye "CABLE Output" kayıt oturumlarını (WASAPI
  `IAudioSessionManager2`) sayar. Ayarlanan süre (varsayılan 10 dk) boyunca hiç uygulama kayıt
  yapmazsa telefona `standby` (v2) / `PSBY` (v1) gider; bir uygulama kayda başlayınca `resume` /
  `PRSM`. Yeni oturum en az 30 sn akar. Çıkış VB-Cable değilse bekleme hiç tetiklenmez.
- **Telefon tetikleyicisi:** 10 dk hiç PC'ye ulaşamazsa mikrofonu kapatır, dakikada bir dener;
  ekran açılınca ya da kablo takılınca hemen dener.
- **Beklemede:** mikrofon kapalı (gizlilik noktası söner), wake lock ve Wi-Fi kilidi bırakılır;
  ön plan servisi ve bildirim kalır. Kontrol bağlantısı açık kalır (Wi-Fi'da 20 sn'de bir ping).
