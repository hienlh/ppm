# ppm/177: nhiều giọng đọc local (VieNeu-TTS, KorvaTTS, ZeroTTS) bên cạnh Supertonic 3

Branch đầu tiên `feat/p177-vieneu` (worktree `~/Projects/ppm-rs-p177`), tách từ main `26c4bf75`. Hai branch sau tách từ main lúc đó: `feat/p177-korva` và `feat/p177-zerotts`.

Bằng chứng giai đoạn 1 nằm ở `~/.cache/p177/README.md`: mẫu nghe, số đo và giấy phép của từng model. Bản tham chiếu Python dùng cho test cũng ở đó: `~/.cache/p177/venvs/*`, `scripts/*_synth.py`.

**Anh chọn (16/12, PM chuyển lời):** "lên plan support hết, trừ cái Supertonic… làm VieNeu trước".
- Hỗ trợ: VieNeu-TTS v3 Turbo (fp32 và int8), KorvaTTS (chạy qua sherpa-onnx) và ZeroTTS.
- **Supertonic 3 giữ nguyên.** Không làm phương án tách câu theo ngôn ngữ. Đường chạy của Supertonic (request, timeout, cách đọc từng mẩu, test) không đổi.

**Sửa theo CHANGES của Codex** (bản `f9863eba`):
1. Chạy thử trên đường dẫn stage rồi mới công bố đã cài, có rollback; mỗi câu trả lời giữ một "lease" trên model suốt cả lần đọc (§1.2).
2. `{}` không còn xoá hết khi có nhiều model; bản cài cũ mặc định là Supertonic; đồng ý giấy phép tính riêng từng model; báo PM lên lịch đồng bộ Android (§1.3).
3. Giữ **một process cho mỗi mẩu**, như code hiện nay; timeout của Supertonic giữ nguyên; đo thời gian nạp lại và khoảng trống giữa các mẩu (§1.4, §3).
4. Chọn model thực một lần cho cả câu trả lời; khi rơi về model khác thì `sid` dùng giọng mặc định của model đó; tín hiệu `language`; cache cũ giữ nguyên (§1.5).
5. Tập file production chỉ có `decode_step` + `decode_shared.data`; spike chạy đủ chuỗi prefill → acoustic → decode_step → PCM; log test model thật phải có trước khi duyệt V5 (§2.1, §2.4, §3).

**Sửa theo CHANGES vòng 2** (bản `73ea35ff`):
1. Giữ `.old` (thư mục và metadata) tới khi cả bản đồng ý lẫn `installed.json` ghi xong; rollback cả metadata và thành phần mới tạo; test ép lỗi ở lần ghi thứ hai (§1.2).
2. Tách `default_reads` (chưa biết ngôn ngữ: status, Preview) khỏi `resolve(lang)`; `spoken.rs` chỉ nhận diện, không lọc ngôn ngữ; test VieNeu + tiếng Nhật khi có và thiếu Supertonic (§1.5).
3. Kênh lỗi: trước stream `409 not_installed`; sau `200 {streamId}` là dòng kết thúc NDJSON `{error,status:422,reason,lang}`, bất kể Listen hay Auto mở stream; web xử lý cả khi Listen nối vào stream Auto; test hai đường (§1.5).

## 0. Những gì đã có và không đổi

- **`speech/tts/`:** engine Supertonic qua C API của sherpa-onnx 2.0.3 (`ffi.rs`, `layout.rs`).
  - **Mỗi mẩu một process** `<bin> __tts_synth__`. `voice_reply/speak.rs:181,192` gọi `Reading::read` lần lượt cho từng mẩu (mẩu mở đầu ~300 ký tự, mẩu giữa ~1.200 ký tự, phần còn lại; tối đa 4.000 ký tự), và `audio.rs:175` spawn một process cho mỗi lần `read`.
  - Process đọc một `Request` JSON từ stdin, in các dòng `ChunkLine` (PCM16 base64 + `sr`), cuối cùng một dòng `Response`.
  - `runner.rs` chạy process trong `systemd-run --user --scope --slice=app.slice`, mỗi lúc một job (`QUEUE`). Timeout là `synth_timeout(chars)`: 90 s, cộng 40 ms cho mỗi ký tự quá 1.000 (4.000 ký tự = 210 s, test `audio.rs:335`).
- **`install.rs`:** tải archive `.tar.bz2` có ghim SHA-256, giải nén vào `*.new`. **Đọc thử một chữ bằng đường dẫn stage** (`install.rs:226`), rồi mới swap-in. `license-accepted.json` hiện được ghi ngay khi bắt đầu cài.
- **`settings.rs`:** row `voice_reply` gồm `when`, `engine` (browser|host), `sid`, `speed`, `quality`.
- **`voice_reply/`:**
  - Haiku viết lại câu trả lời thành văn nói, theo từng mẩu.
  - `audio.rs` ghép các WAV (`join_wavs`, cần cùng tần số mẫu) rồi dùng ffmpeg mã hoá Opus 48 kHz.
  - Cache: một câu trả lời đã đọc được lưu theo khoá session + text/turn (`speak.rs:68,117`, `index.rs`).
- **Thư viện:** `libonnxruntime.so` **1.28.2** nằm sẵn trong `<home>/tts/lib` (đi kèm archive sherpa). Engine mới dùng chung thư viện này. Crate `ort` 2.0.0-rc.15 có API tối thiểu là 17, ORT 1.28 phục vụ được.

## 1. Kiến trúc nhiều engine

### 1.1 Danh mục (catalog)

`catalog.rs` đổi thành **danh sách `ModelSpec`**. Supertonic 3 đứng đầu, giữ nguyên id `supertonic-3` và các asset đã ghim.

| Trường | Ý nghĩa |
|---|---|
| `id` | `supertonic-3`, `vieneu-v3-turbo`, `vieneu-v3-turbo-int8`, `korva-tts`, `zerotts` |
| `engine` | `Supertonic` (dùng cho cả Korva), `VieNeu`, `ZeroTts` |
| `name`, `langs` | Supertonic: 31 ngôn ngữ. Các model còn lại: `["vi","en"]` |
| `voices` | Danh sách `{index, name, gender}`. Có trường `default_voice`: Supertonic 0 (F1), VieNeu là chỉ số của `default_voice` trong file voices |
| `sample_rate` | 44100 (Supertonic, Korva), 48000 (VieNeu, Zero) |
| `license` | `{id, name, url, kind: OpenRail \| Apache2 \| Mit, notice, caveats[]}`. `RESTRICTIONS` chỉ áp cho OpenRAIL |
| `components` | Danh sách id thành phần (§1.2) |
| `needs_mb` | RAM trống cần có: Supertonic 600 (như hiện nay), Korva 900 (RSS đỉnh đo được 739 MB với mẩu 1.198 ký tự, 8 hay 16 bước như nhau, trên 9950X), VieNeu int8 1100, fp32 1700, Zero 1800 |
| `timeout_factor` | Supertonic: 1 (đúng `synth_timeout` hiện nay). Korva: 2 (graph fp32; số đo ở §1.4). VieNeu và Zero: 3 (§1.4) |
| `high_steps` | Số bước khi Quality là High: Supertonic 8, Korva 16 (§5). Fast là 5 cho mọi model. VieNeu và Zero không dùng |

### 1.2 Thành phần dùng chung, cài và gỡ

Mỗi model là một tập **thành phần**. Một thành phần là danh sách file, mỗi file có URL ghim theo revision + SHA-256 + số byte. Thành phần cài ở `<home>/tts/components/<id>/`.

Riêng `sherpa-lib` và `supertonic-3` giữ nguyên đường dẫn cũ (`<home>/tts/lib`, `<home>/tts/models/supertonic-3`), nên bản cài cũ vẫn chạy.

| Thành phần | Nguồn ghim | Dùng cho |
|---|---|---|
| `sherpa-lib` | archive hiện có | Tất cả (sherpa cho Supertonic/Korva, `libonnxruntime` cho VieNeu/Zero) |
| `supertonic-3` | archive hiện có | Supertonic |
| `korva-onnx` | HF `dogenthq/KorvaTTS@e5c8c218…`: `onnx/*`, `voice_styles/*.json` | Korva |
| `vieneu-common` | HF `pnnbao-ump/VieNeu-TTS-v3-Turbo@b5daee79…`: `LICENSE`, `NOTICE`, `onnx_update/config.json`, `onnx_update/tokenizer.json`; GitHub `pnnbao97/VieNeu-TTS@v3.8.7` (`e5013a1c`): `src/vieneu/assets/voices_v3_turbo.json` (sha `16c4fb50…`) | VieNeu |
| `vieneu-fp32` | cùng repo: `onnx_update/vieneu_prefill.onnx`, `vieneu_decode_step.onnx`, `vieneu_acoustic_cached.onnx`, `vieneu_backbone_shared.data`, `vieneu_v3_heads.npz` | VieNeu fp32 |
| `vieneu-int8` | `onnx_int8/`, cùng 5 file trên | VieNeu int8 |
| `moss-codec` | HF `OpenMOSS-Team/MOSS-Audio-Tokenizer-Nano-ONNX@ceff0d07…`: **chỉ** `moss_audio_tokenizer_decode_step.onnx`, `moss_audio_tokenizer_decode_shared.data`, `codec_browser_onnx_meta.json` | VieNeu, Zero |
| `sea-g2p-dict` | release GitHub `pnnbao97/sea-g2p v0.11.0`: `sea_g2p.bin` (62.829.820 B, sha `4346e690…`) | VieNeu |
| `zerotts` | HF `zeroweight-ai/ZeroTTS@18d66815…`: `onnx/{text_encoder,prefix_step,local_frame_decode,voice_encoder}.onnx`, `config.json`, `tokenizer.json`, `null_voice_emb.npy`, `silence_frame.npy`, `voices/*/{voice.bin,meta.json}` | Zero |

- **Codec chung giữa VieNeu và Zero:** `moss_audio_tokenizer_decode_step.onnx` và `decode_shared.data` của ZeroTTS trùng SHA-256 với OpenMOSS, nên Zero dùng `moss-codec`. File meta của hai bên khác nhau; Zero chỉ dùng meta của OpenMOSS sau khi một test xác nhận hai khối `streaming_decode` giống nhau.
- **Không tải:** `encode*` và `decode_full*` (production không dùng), `speaker_encoder`/`denoiser` (chưa nhân bản giọng).
- **URL:** dạng `https://huggingface.co/<repo>/resolve/<commit 40 hex>/<path>` hoặc release đã ghim. Một test offline từ chối URL có `main` và URL không ghim.

**Cài một model** (`install::start(model)`):
1. Giữ `JobSlot`: mỗi lúc chỉ một lần cài hoặc gỡ.
2. Kiểm dung lượng ổ đĩa: tổng số byte của các thành phần còn thiếu × 2,2.
3. Tải từng thành phần còn thiếu vào `<…>.new`: kiểm SHA-256 và số byte; archive thì giải nén như hiện nay. Model Korva được chuyển định dạng ngay trong stage (§5).
4. **Đọc thử một chữ bằng đường dẫn stage:** `Request` của mọi engine trỏ đến thư mục của từng thành phần, nên đưa được đường dẫn stage cho thành phần mới và đường dẫn thật cho thành phần đã có. Lỗi thì xoá stage, không có gì được công bố.
5. **Swap-in, ghi metadata, rồi mới dọn: một giao dịch có rollback.**
   - a. Mỗi thành phần: nếu `target` đã có thì đổi tên thành `target.old`; rồi `.new` → `target`. Ghi lại từng bước đã làm (`had_old` hay `fresh`).
   - b. Lưu bản sao của hai file metadata hiện có (`license-accepted.json`, `installed.json`) thành `*.old`; file nào chưa có thì ghi nhận là "chưa có".
   - c. Ghi bản đồng ý giấy phép của **model này** rồi `installed.json`, mỗi file bằng ghi `*.tmp` + `fsync` + rename.
   - d. **Chỉ khi cả hai lần ghi ở c thành công** mới xoá các `target.old` và `*.old` của metadata.
   - **Rollback** khi bất kỳ bước nào trong a–c lỗi (đổi tên lỗi, hết đĩa lúc ghi metadata…):
     - metadata: trả `*.old` về chỗ cũ; file trước đó chưa có thì xoá file vừa ghi;
     - thành phần `had_old`: xoá `target` mới, trả `target.old` → `target`;
     - thành phần `fresh` (lần cài này mới tạo, chưa từng có bản cũ): xoá `target`;
     - xoá mọi `.new`/`*.tmp` còn sót. Bản cũ, cả thư mục lẫn metadata, giống hệt trước khi cài.
   - Lúc khởi động, một lần cài dở (còn `*.old` hoặc `.new`) được rollback theo cùng quy tắc, trước khi đọc catalog.
   - **Nhật ký giao dịch** (lưu ý của Codex khi APPROVE 562e0ff7): trước bước a, ghi bền `install-txn.json` (tmp + fsync + rename) liệt kê từng thành phần và metadata cùng trạng thái `fresh`/`had_old`, `phase: "swapping"`. Sau bước c, đổi thành `phase: "committed"` (ghi bền) rồi mới dọn ở bước d; dọn xong thì xoá nhật ký. Khởi động: `swapping` → rollback theo nhật ký; `committed` → chỉ dọn tiếp, không bao giờ rollback. Chỉ nhìn `.old`/`.new` thì bỏ sót lần cài `fresh` bị ngắt sau lần rename cuối, và có thể rollback nhầm khi đang dọn. Test hai điểm ngắt: sau rename cuối (trước khi ghi metadata) và giữa lúc dọn.
6. Bản đồng ý giấy phép chỉ được ghi ở bước 5c. Code hiện nay ghi ngay lúc bắt đầu; đổi lại thành giữ trong `Job`.

**Lease trên model đang đọc.**
- Mỗi lần đọc một câu trả lời (`Reading::start` → `finish`/drop) giữ một `ModelLease` cho model đã chọn và các thành phần của nó, **qua cả khoảng giữa các mẩu**.
- Code hiện nay chỉ tính "đang bận" khi một process đang chạy (`runner::busy()`), nên Remove có thể chen vào giữa hai mẩu. Lease đóng khe đó.
- Remove từ chối model, hay thành phần, đang có lease ("A reply is being read aloud; try again in a moment").
- Install của một model khác vẫn chạy được, vì không đụng thành phần đang có lease. Một thành phần đang có lease thì không bao giờ bị swap.

**Gỡ** (`POST /api/speech/tts/uninstall`):
- `{model: id}`: gỡ model đó. Chỉ xoá thành phần không còn model đã cài nào dùng; `sherpa-lib` chỉ xoá khi không còn model nào. Xoá cả bản đồng ý giấy phép của model đó.
- `{}` (web và Android cũ gửi đúng thế này: `voice-reply-client.ts:30`, Android `ApiClientVoiceReply.kt:25`):
  - Chưa cài gì, hoặc chỉ có `supertonic-3`: **xoá hết như hiện nay**.
  - Có từ hai model trở lên, hay có một model khác Supertonic: **409** "Several voice models are installed; name the one to remove". Không xoá gì.
- `{all: true}`: xoá hết, phải gửi tường minh.
- `{model}` sai hay không có trong catalog: **400**, không xoá gì. Không bao giờ rơi về xoá hết.

**Test (V1):**
- probe lỗi: không có gì được công bố, không còn `.new`/`.old`, không có bản đồng ý;
- đổi tên lỗi ở thành phần thứ hai (giả lập bằng thư mục chỉ đọc): thành phần đầu được trả lại;
- **ép lỗi ở lần ghi metadata thứ hai** (`installed.json`, qua seam ghi file): bản đồng ý vừa ghi bị gỡ (hoặc trả về bản cũ), thành phần `had_old` trở lại bản cũ, thành phần `fresh` bị xoá, không còn `.old`/`.new`/`.tmp`, Supertonic đã cài vẫn đọc được;
- ép lỗi ở lần ghi thứ nhất (bản đồng ý): như trên;
- khởi động khi còn một lần cài dở: rollback như trên;
- đọc đồng thời: Remove trong lúc lease đang giữ (giữa hai mẩu) bị từ chối, còn Install model khác thì chạy;
- gỡ `vieneu-v3-turbo-int8` khi fp32 còn cài: `moss-codec`, `vieneu-common`, `sea-g2p-dict` còn nguyên, `vieneu-int8` mất;
- các ca `{}`, `{all:true}`, `{model:"x"}`.

### 1.3 Settings, status và client cũ

- **Row `voice_reply`** thêm `model`, mặc định `supertonic-3`. Row cũ (không có `model`) đọc ra đúng như hôm nay.
- **`sid`** là chỉ số giọng **của `model`**; `normalize` giới hạn theo số giọng của model đó, ngoài khoảng thì lấy `default_voice` của model đó.
- `quality` chỉ áp cho Supertonic/Korva: High là `high_steps` của model thật sự đọc (Supertonic 8, Korva 16), Fast là 5. Mẩu nào Supertonic 3 đọc thay Korva thì đọc 8 bước. `speed` chỉ áp cho Supertonic/Korva, Settings ghi chú điều này. VieNeu và Zero bỏ qua cả hai.
- **`POST /install`:**
  - Không có `model` (client cũ gửi `{acceptLicense:true}`): coi là `supertonic-3`. Bản đồng ý chỉ tính cho model được cài; mỗi model phải có `acceptLicense` riêng.
  - `license-accepted.json` thành map `{modelId: {license, at}}`. Đọc được dạng cũ (một object) và coi đó là đồng ý cho `supertonic-3`.
- **`GET status`** giữ các trường cũ: `installed`, `voices`, `restrictions`, `license`, `downloadBytes`, `job`.
  - Các trường đó mô tả **model mặc định** `default_reads()` (§1.5): phép chọn khi **chưa biết ngôn ngữ**, khác với `resolve(lang)` của một câu trả lời. Không có model nào cài thì chúng mô tả model trong settings.
  - Thêm `models: [{id, name, langs, voices, defaultVoice, sampleRate, license, installed, downloadBytes, cpuNote, int8Supported}]` và `reads: {model, sid} | null`.
- **Client cũ** (web trước bản này, Android hiện tại): cài và gỡ Supertonic như hôm nay; cài thêm model khác thì Remove trên client cũ nhận 409 có lời giải thích. Test: body của client cũ, cả install lẫn uninstall.
- **Android:** báo PM lên lịch đồng bộ `ppm-android` (chọn model, gỡ theo `model`), theo quy tắc "Android theo mọi tính năng web của ppm-rs" (m-414fd366). Không làm trong branch này.
- **Contract test phải sửa cùng branch:** p8-voice-parity, h2/p8, p89, p1 (m-0a873364). `docs/ts-sync.md` → Deliberate differences.

### 1.4 Process: vẫn một process mỗi mẩu

- **Quyết định:** giữ **một process `__tts_synth__` cho mỗi mẩu**, như code hiện nay. Không có giao thức nhiều mẩu.
  - VieNeu nạp model 0,8–1,2 s mỗi process. Một câu trả lời 4.000 ký tự có tối đa ~4 mẩu, tức thêm ~3–4 s CPU.
  - Mẩu sau được đọc trong lúc mẩu trước đang phát (đọc nhanh hơn thời gian nghe), nên thời gian nạp lại thường bị che. Số đo thật nằm ở §3 mục 7.
- **`Request`** thêm `engine` (`#[serde(default)]`, mặc định `supertonic`, không serialize cho Supertonic). JSON Supertonic giữ nguyên từng byte, có test.
  - Korva là request Supertonic với `model_dir` khác.
  - `engine:"vieneu"` mang `common_dir`, `graphs_dir`, `codec_dir`, `dict_path`, `voice`, `threads`, `seed?`, `stream`. Zero tương tự.
  - Đường dẫn thành phần được truyền vào từng cái một, nên probe lúc cài dùng được thư mục stage (§1.2).
- **Timeout:**
  - Supertonic: `synth_timeout(chars)` **giữ nguyên** (4.000 ký tự = 210 s; test `audio.rs:335` giữ nguyên).
  - Korva: mỗi mẩu chờ `synth_timeout(chars) × 2`; probe lúc cài và preview (nút Listen trong Settings) chờ cố định `SYNTH_TIMEOUT` 90 s × 2 = 180 s. Graph của Korva là fp32, nặng hơn bản int8 của Supertonic 3.
    - Đo 17/12 trên 9950X ở 16 bước (High), log `~/.cache/p177/k1/logs/k1b-timeout.log`. Đủ CPU: 3.999 ký tự mất 20,6 s, tức 5% giới hạn 420 s (8 bước: 11,6 s). Chỉ còn một nhân (`CPUQuota=100%`): 3.999 ký tự 90 s (21%). Còn nửa nhân (`CPUQuota=50%`): 1.199 ký tự 62 s (32% của 196 s), 2.499 ký tự 128 s (43% của 300 s).
    - 16 bước chậm hơn 8 bước khoảng 1,7 lần; hệ số 2 vẫn đủ nên giữ nguyên.
  - `needs_mb` là RAM trống tối thiểu để bắt đầu đọc, không phải RSS. Với Korva, 900 MB phủ RSS đỉnh 739 MB; ngưỡng chung 2048 MB của `commit_exhausted` vẫn lớn hơn. Korva dùng engine Supertonic nên scope của nó không có `MemoryMax`.
  - VieNeu/Zero: `synth_timeout(chars) × timeout_factor (3)`. Mẩu 1.200 ký tự được (90 + 8) × 3 = 294 s (`audio.rs`: 90 s + 40 ms cho mỗi ký tự quá 1.000). Ở 9950X mẩu đó cần ~50 s; hệ số 3 chừa chỗ cho máy yếu.
- **Giới hạn tài nguyên** (chỉ với engine mới; Supertonic giữ nguyên lệnh hiện nay):
  - `runner.rs` thêm `-p MemoryMax=<needs_mb × 1,5>M -p CPUWeight=50` vào scope.
  - ORT: `intra_op` = min(số nhân vật lý / 2, 8), `inter_op` = 1, tắt spinning.
  - `memory_too_low()` dùng `needs_mb` của model sẽ đọc. Vẫn chỉ một lần đọc mỗi lúc (`QUEUE`).
  - Ngoài lần kiểm sớm (đầu Reading, preview), runner kiểm lại ngay trước khi spawn, sau khi đã lấy `QUEUE` (`MemoryGate`), cho probe cài đặt, preview và từng mẩu: RAM có thể tụt khi chờ hàng đợi, khi đang tải hay giữa hai mẩu. Thiếu thì không spawn: mẩu đã đọc xong được giữ, probe không swap gì vào và không ghi licence. Ngưỡng 2048 MB của `commit_exhausted` vẫn áp dụng (Codex, review V5).
- **Ngắt và lỗi** (dùng lại hành vi hiện có): Stop hay Remove (bị lease chặn) không làm hỏng file đã có. Một mẩu sau bị lỗi thì giữ phần đã đọc (như test `audio.rs:293`). Process bị kill khi hết timeout.

### 1.5 Chọn model thực: một lần cho cả câu trả lời

Hai phép chọn, tách riêng:
- **`default_reads(settings, installed) -> Option<Reads{model, sid}>`**, khi **chưa biết ngôn ngữ**: `settings.model` nếu đã cài (sid = `settings.sid`), không thì `supertonic-3` nếu đã cài (sid = `default_voice` của nó), không thì `None`. Chỉ dùng cho `status` (`installed`, `voices`, `reads`), dòng "Reads with" và Preview. Không bao giờ dùng để đọc một câu trả lời.
- **`resolve(settings, installed, lang) -> Result<Reads, Refused{reason, lang}>`**, khi **đã biết ngôn ngữ** của một câu trả lời. Đây là nơi **duy nhất** xét model nào đọc được ngôn ngữ nào.

**Nhận diện ngôn ngữ không lọc theo khả năng đọc.**
- Code hiện nay lọc ngay trong `spoken.rs`: `language_for` bỏ gợi ý không có trong `SUPERTONIC_LANGS` (`spoken.rs:295`), nhánh `Ready` (`:340`), câu trả lời của Haiku (`:372`) và nhánh fallback (`:381`) trả `None` khi ngôn ngữ không đọc được. Lọc ở đó (theo Supertonic hay theo model đã chọn) làm mất `lang` trước khi biết còn model nào đọc được nó.
- Đổi lại: `spoken.rs` chỉ **nhận diện**. Nó giữ mọi mã ngôn ngữ hợp lệ (`^[a-z]{2,3}(-[A-Za-z0-9]{2,8})?$`) từ gợi ý, từ Haiku, hoặc từ chữ cái, và trả `SpokenText{lang,…}` kể cả khi chưa model nào đọc được `lang`. `plan()` không trả `None` vì ngôn ngữ nữa; nó chỉ trả `None` khi không có gì để đọc.
- `speak.rs` gọi `resolve(lang)` ngay sau khi có `SpokenText` của mẩu mở đầu, trước `Reading::start`.
- Khi chỉ có Supertonic, kết quả giữ như hôm nay (ngôn ngữ ngoài 31 ngôn ngữ thì không đọc), nhưng lý do giờ là `language` thay vì "nothing to read". Có test.
- Mẩu sau đọc theo ngôn ngữ của mẩu mở đầu bằng cùng `Reads`, như code hiện nay. Mẩu mà Haiku nói là ngôn ngữ model đó không đọc được thì bị bỏ qua (`continue`), như hôm nay.

**`resolve`:**
- **Gọi một lần** cho cả câu trả lời. Mọi mẩu sau dùng cùng `Reads`: một câu trả lời là một model và một giọng, nên `join_wavs` luôn ghép được cùng tần số mẫu và stream gửi một `sr` duy nhất. Có test.
- **Thứ tự chọn:**
  1. `settings.model` nếu đã cài và có `lang` trong `langs`; dùng `sid` = `settings.sid`.
  2. Nếu không: `supertonic-3` nếu đã cài và đọc được `lang`; dùng `sid` = `default_voice` của Supertonic (0), **không** dùng `settings.sid`. Ví dụ VieNeu giọng 24 không đem sang Supertonic vốn chỉ có 10 giọng.
  3. Nếu không: `Refused{reason, lang}`, với `reason` = `not_installed` (không model nào) hoặc `language` (có model nhưng không model nào đọc được `lang`).
- **Test của `resolve`:**
  - chọn VieNeu (sid 24), câu trả lời tiếng Nhật (`ja`), có Supertonic → `Reads{supertonic-3, sid 0}`;
  - cùng ca, không có Supertonic → `Refused{language, "ja"}`;
  - chọn VieNeu sid 24, `vi` → `Reads{vieneu-v3-turbo, 24}`;
  - chọn VieNeu nhưng chưa cài, `vi`, có Supertonic → `Reads{supertonic-3, 0}`;
  - không cài gì → `Refused{not_installed}`.
  - Test đầu-cuối qua `spoken.rs` + `speak.rs` (Haiku giả trả `ja`): `lang` còn nguyên tới `resolve`, không bị lọc trước đó.

**Kênh trả lỗi: trước và sau khi tạo stream.**
- **Trước khi tạo stream** (`post_speak`, `tts/mod.rs:200–226`): lúc này chưa biết ngôn ngữ (cần Haiku), nên chỉ có một lỗi là chưa cài model nào. Giữ `409` như hôm nay, thêm `reason:"not_installed"` vào body. `installed()` đổi thành "có ít nhất một model đã cài". Cache hit trả `entry` như hôm nay.
- **Sau khi đã trả `200 {streamId}`** (`tts/mod.rs:226`), mà `speak.rs` mới biết `lang` ở `:176–181`: mọi lỗi muộn đi qua **dòng kết thúc NDJSON của stream**.
  - `stream::Outcome::Failed` thêm `reason: Option<String>` và `lang: Option<String>` (không serialize khi `None`, nên các dòng cũ giữ nguyên từng byte, có test).
  - `resolve` từ chối thì luôn tạo `{"error":"This voice cannot read <lang>","status":422,"reason":"language","lang":"ja"}`, **bất kể `job.requested`**. Code hiện nay đổi lỗi của Auto-listen (`requested:false`) thành `503` chung chung (`speak.rs:76`); như vậy một Listen nối vào stream Auto đang chạy (`speak::start` trả stream đã có) chỉ thấy `503`. Lý do `language` phải nằm trong `Outcome` của stream chứ không phụ thuộc vào ai mở nó.
- **Web** (`voice-reply-store.ts:327`): dòng kết thúc có `reason:"language"` thì hiện "This voice cannot read <lang>" (tên ngôn ngữ qua `Intl.DisplayNames`), không bao giờ chuyển sang giọng trình duyệt. `listenMode` vẫn chỉ xét `installed`. Áp cho cả stream do Listen mở lẫn stream Auto mà Listen nối vào.
- **Auto-listen:** không ai bấm nên không có thông báo lỗi. Server phát thêm `voice-reply:skipped {sessionId, keys, reason, lang}` trên `/ws/global`; web chỉ ghi log ở console.
- **Telegram:** không có voice note. Nếu lý do là `language` thì gửi một ghi chú chữ cho mỗi chat (giống `deliver_no_voice` hiện có), mỗi chat chỉ một lần cho mỗi ngôn ngữ.
- **Test hai đường:**
  - trước stream: không cài gì → `409 {reason:"not_installed"}`, và không tạo stream nào;
  - sau stream: Listen câu trả lời tiếng Nhật chỉ có VieNeu → `200 {streamId}`, rồi dòng cuối `{…,"status":422,"reason":"language","lang":"ja"}`;
  - Auto đang đọc câu trả lời đó, Listen nối vào → Listen nhận cùng dòng `422 language` (không phải `503`);
  - Auto → `voice-reply:skipped` + Telegram đúng một ghi chú;
  - web (vitest): dòng `reason:"language"` → thông báo đúng, không gọi giọng trình duyệt.
- **Preview** (Settings → Listen, `mod.rs:146`): đọc bằng `default_reads` (model và giọng mặc định); câu mẫu theo ngôn ngữ đầu tiên của model có câu mẫu, nên luôn đọc được.
- **Cache theo session + text/turn** (`speak.rs:68,117`): **giữ bản ghi cũ**. Câu trả lời đã đọc thì Listen vẫn phát file cũ, kể cả khi đã đổi model; chỉ câu trả lời mới đọc bằng model mới. `Entry` thêm `model` để biết file được đọc bằng gì. Không tự đọc lại, vì tốn Haiku và CPU, và file cũ vẫn đúng nội dung.

### 1.6 Web (Settings → Voice → Read aloud → PPM voice on this computer)

- Khung chọn model: mỗi model là một thẻ có tên, ngôn ngữ, dung lượng tải, `cpuNote`, nhãn giấy phép và nút Install/Remove riêng có tiến độ.
- Đã cài: chọn model đọc, chọn giọng, Listen. Dòng "Reads with: <model> · <voice>" lấy từ `reads` (= `default_reads`).
- Thẻ giấy phép theo `kind`: OpenRAIL giữ như hôm nay; Apache/MIT có tên, link, NOTICE, `caveats` và ô tick đồng ý.
- VieNeu int8 khi `int8Supported = false`: khoá Install và ghi lý do.
- Chữ trên giao diện bằng tiếng Anh. Chạy toàn bộ `tests/web` trong một process (m-c77f7175).

## 2. VieNeu-TTS v3 Turbo chuyển sang Rust (branch `feat/p177-vieneu`)

Tham chiếu là `vieneu==3.8.7` + `sea-g2p 0.11.0` + `tokenizers 0.22.2` (venv `~/.cache/p177/venvs/vieneu`), đường chạy `vieneu/_v3_turbo_engine/onnx_runtime_lite.py` và `vieneu_utils/`.

### 2.1 ONNX Runtime và spike

- **Crate:** `ort` 2.0.0-rc.15, `default-features = false`, `features = ["load-dynamic"]`, không bật feature `api-*` nào cao hơn 28. Lúc chạy: `ort::init_from(<lib_dir>/libonnxruntime.so|.dylib|onnxruntime.dll)`. Không dùng `download-binaries`.
- **Spike (V2), đúng tập production.** Trên `libonnxruntime` 1.28.2 đóng gói với sherpa, cho **cả fp32 và int8**:
  - nạp `vieneu_prefill.onnx`, `vieneu_decode_step.onnx`, `vieneu_acoustic_cached.onnx` (với `vieneu_backbone_shared.data`), `vieneu_v3_heads.npz`, `moss_audio_tokenizer_decode_step.onnx` (với `moss_audio_tokenizer_decode_shared.data`);
  - chạy một chuỗi trọn **prefill → acoustic (16 kênh) → decode_step → codec decode_step → PCM** cho một câu ngắn, ghi ra WAV khác rỗng.
  - Không dùng `encode*` hay `decode_full*`, và không đọc gì từ cache HF của Python: file tải theo catalog vào một home scratch.
  - Thiếu toán tử hay lệch API thì báo PM, kèm phương án (chỉ fp32, hoặc ORT chính thức có ghim làm thành phần riêng).
- **Windows/macOS:** kiểm archive lib sherpa có kèm `onnxruntime.dll`/`.dylib`; chạy `cargo check --target x86_64-pc-windows-gnu` theo recipe sẵn có.

### 2.2 Phần xử lý chữ

- **sea-g2p:** vendor `sea-g2p-rs` 0.11.0 (commit `b98ca19a`, Apache-2.0) vào `vendor/sea-g2p/`, kèm LICENSE và ghi nguồn; tắt feature `python`. Gọi `Normalizer::new("vi", Some(dict))` và `G2PEngine::new(dict)`, như `capi.rs`. Kiểm xung đột phiên bản của `regex`, `fancy-regex`, `once_cell`, `memmap2`, `rayon`, `unicode-normalization` trước khi vendor.
- **Chuyển từ Python:**
  - `phonemize_text.py`: `normalize_to_chunks_v3_with_gaps`, `_merge_short_chunks`, `phonemize_text_with_emotions`. Gỡ thẻ cảm xúc ra thay vì đọc chúng.
  - `core_utils.py`: chia câu, gom mẩu, khoảng lặng (`_classify_gap`, `gaps_to_silence`), `max_expected_frames`, `is_cue_only`, `trim_and_fade`, `edge_silence`, `join_audio_chunks`, `pause_pad_samples`.
- **Tokenizer:** crate `tokenizers`, `default-features = false, features = ["fancy-regex"]`, không kéo `onig`. Ghi kích thước binary và thời gian build trước và sau. Nếu tăng nhiều thì so chi phí bảo trì của một bộ BPE tự viết với chi phí dùng crate, rồi hỏi PM; không tự viết chỉ vì một ngưỡng.

### 2.3 Mô hình ngôn ngữ (`speech/tts/vieneu/engine.rs`)

- **`npy.rs`:** đọc `.npz` (zip, crate `zip` đã có) chứa các file `.npy` kiểu `<f4`/`<f8`/`<i8`, thứ tự C.
- **Nhúng và mỏ neo giọng:**
  - `text_emb[rows[:,0]] + Σ audio_emb[ch][code]·valid + anchor`.
  - `anchor` = LayerNorm(`xvec_w · spk + b`).
  - H=768, n_vq=16, Va=1024.
- **Prompt:** `[style_id, tps] + phone_ids + [tpe]`, rồi các hàng `ref_slot` + `ref_codes`. Lấy `ref_codes` (khoá `style`) và `speaker_emb` từ `voices_v3_turbo.json`.
- **Vòng sinh:**
  - `prefill` → `h` + KV cache 12 lớp.
  - Mỗi frame: `acoustic_cached` chạy 16 bước, mỗi kênh lấy mẫu một mã từ logits `hidden · audio_emb[ch]ᵀ`. `eos` = argmax(`slot0 · text_embᵀ`) == `eos_speech`.
  - Sau đó `decode_step` với `position = Tprompt + t`.
- **Lấy mẫu (khớp `_sample`):** phạt lặp 1,2 theo cửa sổ trượt 64 frame mỗi kênh, rồi `temperature` 0,8 → top-k 25 → sắp xếp → softmax → top-p 0,95. RNG là xoshiro256** tự viết (seed qua SplitMix64), không dùng crate `rand`: cùng `seed` cho cùng dãy số ngẫu nhiên trên mọi bản build. **Không** có nghĩa là cùng giọng đọc trên mọi bản ONNX Runtime: logits khác nhau ở chữ số cuối giữa hai bản ORT thì một lựa chọn sát nút có thể rẽ khác (§3 mục 3). `temperature = 0` cho argmax. Cửa sổ phạt `0` giữ mọi mã mãi mãi, như `window <= 0` của bản Python. (Đổi ở V4/V5 theo lưu ý của Codex.)
- **Giới hạn và babble guard:** số frame = min(300, `max_expected_frames`). Babble guard (`babble_suspect`/`babble_prefer`, sinh lại tối đa `BABBLE_MAX_RETRIES` lần) chỉ áp cho mẩu chữ không stream (§2.4).

### 2.4 Codec MOSS stream và cách phát

- **Codec:** chỉ `moss_audio_tokenizer_decode_step.onnx` (+ `decode_shared.data`).
  - Trạng thái khởi tạo theo `codec_browser_onnx_meta.json` → `streaming_decode` (`cached_positions` = −1).
  - Mỗi lần gọi lấy `audio[0].mean(0)[:audio_lengths]`.
  - Giải mã cả mẩu cũng dùng decode_step theo cửa sổ 25 frame, như `_decode_codes` của Python. Python ghi là `decode_full` tốn 9,4 GB cho 30 s tiếng.
- **Lịch giải mã:** 4 frame đầu, rồi 6, 8, 25 tuỳ lượng âm thanh đã phát còn dư (`_target()`). Mỗi lần giải mã là một `ChunkLine` (`sr` 48000).
- **Mẩu chữ trong một process:**
  - Văn bản của một mẩu (Haiku) được chia tiếp thành mẩu chữ ≤ 256 ký tự (`normalize_to_chunks_v3_with_gaps`).
  - Mẩu chữ đầu stream từng frame. Các mẩu chữ sau sinh trọn (có babble guard) rồi gửi.
  - Khoảng lặng giữa hai mẩu chữ theo `gaps_to_silence` (khớp `join_audio_chunks`), không dùng `pauses.rs`: chỉ chèn số mẫu 0 còn thiếu (`pause_pad_samples`) trước mảnh đầu của mẩu sau, không cắt mép. Bản Python v3 Turbo (`infer`, `infer_stream`) không gọi `trim_and_fade`; hàm đó chỉ có ở v3 Nano, nên V5 không dùng nó (sửa ở V5).
  - WAV cuối process bằng đúng ghép các `ChunkLine` đã gửi; có test.

### 2.5 Thứ tự commit trong `feat/p177-vieneu`

| # | Commit | Kiểm chứng |
|---|---|---|
| V1 | Catalog + thành phần + cài (probe trên stage, swap + metadata có rollback) + lease + gỡ theo model + bản đồng ý dạng map + `model`/`reads` trong settings/status + `default_reads`/`resolve` + `spoken.rs` chỉ nhận diện + `reason`/`lang` trong dòng kết thúc stream (§1.5), với Supertonic là model duy nhất | unit §1.2/§1.3/§1.5; request Supertonic giữ nguyên byte; `synth_timeout` giữ nguyên; contract p8/h2/p89/p1 xanh |
| V2 | `ort` load-dynamic + `npy.rs` + tokenizer + spike §2.1 | log spike fp32/int8 (WAV khác rỗng); tokenizer khớp id với fixture |
| V3 | `vendor/sea-g2p` + phần chữ | fixture vàng phần chữ (§3) |
| V4 | Mô hình ngôn ngữ + lấy mẫu + babble guard | unit lấy mẫu; vàng greedy (§3) |
| V5 | Codec stream + engine `vieneu` trong `__tts_synth__` + MemoryMax/CPUWeight/timeout_factor cho engine mới | **log test model thật `#[ignore]` đính kèm khi gửi duyệt** (§3 mục 3–4, 6); e2e scratch §3 mục 7 |
| V6 | Web (chọn model, giọng, thẻ giấy phép, int8 gate, tín hiệu `language`) + `docs/ts-sync.md` | tests/web (một process), e2e Playwright trên ppm-rs scratch |

- Mỗi commit gửi Codex `01a27d1c` duyệt đúng SHA trước khi giao merger.
- Cargo chạy theo recipe 12G: `flock ~/.cache/ppm-rs-12g-test.lock`, `env -u PPM_RS_CLAUDE_SDK_HOST -u NOTIFY_SOCKET`, `CARGO_INCREMENTAL=0`, codegen-units 256, debug 0; trước đó kiểm netconsole, freeze-watch và btrfs.
- Danh tính commit theo git config (thawngho), như các branch khác.

## 3. Test: so với bản Python tham chiếu

**Fixture vàng:** `tests/fixtures/tts/gen_vieneu_golden.py` chạy tay bằng `python -I` trong venv tham chiếu, ghi phiên bản gói và revision model vào fixture. Bộ câu: 6 câu của p177, đoạn 552 ký tự, và khoảng 30 ca biên (số, viết tắt, `<en>`, dấu câu lặp, câu dài hơn 256 ký tự, chuỗi rỗng, chỉ có dấu câu).

1. **Phần chữ.**
   - Văn bản → mẩu + khoảng lặng: khớp chính xác, chạy trong mọi lần `cargo test`.
   - Âm vị (cần từ điển 63 MB): `#[ignore]` với `PPM_RS_TTS_ASSETS=<dir>`, khớp chính xác.
2. **Tokenizer:** âm vị → id khớp chính xác.
3. **Mô hình** (`#[ignore]`, file tải theo catalog vào home scratch):
   - prompt embeds `atol 1e-4`; hidden sau prefill `atol 1e-3`;
   - **Tiêu chí đã đổi ở V4** (Codex duyệt e5716f1f). Bản cũ đòi greedy fp32 tự chạy có 20 frame đầu trùng và ≥ 90 % frame trùng; chính bản Python trượt tiêu chí đó khi so với chính nó giữa ORT 1.28.0 và 1.32 (rẽ ở frame 1, 23, 35 của ba câu, mọi chỗ rẽ là lựa chọn sát nút, chênh < 0,07 trên logit cao nhất ~6). Tiêu chí thay thế, với frame của bản tham chiếu nạp lại (teacher-forced) ở mọi frame:
     - hidden trước mỗi frame, từng giá trị: fp32 ≤ 1e-3, int8 ≤ 2e-2;
     - mỗi lựa chọn mã (16 kênh × mọi frame), dùng đúng bộ lấy mẫu production với `temperature 0`: chỉ được lệch khi sát nút (fp32 chênh ≤ 0,1, int8 ≤ 0,6) và ít (fp32 ≤ 5 ‰, int8 ≤ 150 ‰ trên 6 câu); logit NaN/vô cực là trượt;
     - điểm kết thúc câu đúng frame cuối của bản tham chiếu;
     - tự chạy: chỉ xét độ dài (fp32 ± 2 frame, int8 ± 10 %).
   - fp32 so với cả ORT 1.28.0 lẫn 1.32; int8 so với 1.28.0 (bản PyPI gần nhất với 1.28.2 của sherpa), còn 1.32 chỉ báo số. Các ngưỡng đo từ độ lệch của chính bản Python giữa hai bản ORT (`tests/fixtures/tts/vieneu_forced_baseline.py`). Nguyên nhân độ lệch int8 chưa được chứng minh là chỉ do kernel.
4. **Codec và cách phát:**
   - Một chuỗi mã cố định → wav khớp Python, max abs err ≤ 1e-3.
   - Giải mã stream theo lịch = giải mã cả mẩu theo cửa sổ 25.
   - **PCM gửi qua stream = WAV cuối process**, kể cả khoảng lặng `pause_pad_samples` giữa các mẩu (không `trim_and_fade`, xem §2.4), so từng mẫu.
   - Khoảng lặng giữa các mẩu chữ đúng `gaps_to_silence`, sai số ± 1 mẫu.
5. **Lấy mẫu:** cùng seed thì cùng kết quả; top-k/top-p cắt đúng; cửa sổ phạt lặp 64; `temperature 0` cho argmax.
6. **Hiệu năng** (`#[ignore]`, 9950X, 8 luồng, 6 câu + đoạn 552 ký tự). Ngân sách theo số đo Python ở p177:

| | fp32 | int8 |
|---|---|---|
| RTF đoạn | ≤ 0,75 | ≤ 0,6 |
| Mẩu đầu tiên sau khi nạp | ≤ 0,5 s | ≤ 0,5 s |
| Nạp model | ≤ 1,5 s | ≤ 1,5 s |
| RSS đỉnh | ≤ 1,7 GB | ≤ 1,1 GB |

7. **e2e nhiều mẩu** (kit `~/.cache/p156/e2e`, m-3e114646) trên ppm-rs scratch, cài VieNeu vào home scratch.
   - **Đọc:** câu trả lời 2.165 và 3.851 ký tự (`e2e/long-answer-vi*.md`, 3–4 mẩu). Ghi:
     - thời điểm có tiếng đầu tiên;
     - thời gian nạp của từng process (`loadMs`);
     - **khoảng trống thật giữa các mẩu** ở phía trình duyệt (khựng nếu có);
     - tổng CPU;
     - file ogg Telegram.
   - Đặt cạnh số đo Supertonic cùng kit (p156: không khựng).
   - **Ngắt và lỗi:**
     - Stop giữa mẩu thứ hai;
     - kill process giữa mẩu: giữ phần đã đọc;
     - Remove giữa hai mẩu: bị lease chặn;
     - không đủ RAM: từ chối trước khi spawn.
8. **Nghe kiểm:** Whisper nghe lại 6 câu chỉ để sàng lọc, vì nó có thể nghe sai. Câu nào bị nghi thì phân xử bằng nghe lại: ghi mẫu vào `~/.cache/p177/v5/` kèm bảng câu → kết quả Whisper → nhận xét, và nhờ PM/anh nghe những câu có tranh cãi trước khi duyệt V5.

## 4. Rủi ro và cách xử lý

- **int8 cần VNNI:** `int8Supported` = `is_x86_feature_detected!("avx512vnni") || ("avxvnni")`; false trên aarch64 cho tới khi đo. Gate cả Install lẫn lúc đọc; máy không hỗ trợ thì dùng fp32 nếu đã cài, không thì `None`.
- **ORT của sherpa thiếu toán tử hay lệch API:** spike §2.1 ở V2, trước khi viết phần còn lại.
- **Lấy mẫu ngẫu nhiên đọc lệch:** babble guard + nghe kiểm §3.8. Nếu vẫn nhiều thì đo `temperature` 0,6 trước và sau.
- **Dung lượng:** VieNeu fp32 ~0,6 GB, int8 ~0,3 GB, Zero ~0,95 GB, Korva 0,4 GB. Kiểm ổ đĩa trước khi tải; Settings ghi dung lượng.
- **CPU:** VieNeu/Zero tốn gấp ~10 lần Supertonic. `CPUWeight=50`, mỗi lúc một lần đọc, `timeout_factor`. Lần probe lúc cài đo RTF; nếu > 0,9 thì Settings cảnh báo.
- **Giấy phép:**
  - VieNeu Apache-2.0, giữ NOTICE. MOSS Apache-2.0. sea-g2p Apache-2.0, ghi nguồn trong `vendor/`. Zero MIT.
  - Korva Apache-2.0, nhưng **giấy phép của PhoAudiobook không được ghi**, và thẻ giấy phép nói rõ điều này.
  - Không ship model trong binary.
- **Client cũ và Android:** §1.3.
- **Binary và thời gian build:** ghi số đo trước và sau khi thêm `ort`, `tokenizers`, sea-g2p.

## 5. KorvaTTS (`feat/p177-korva`, sau VieNeu): ước 1–2 ngày

- Mục catalog `korva-tts`, engine `Supertonic`, thành phần `korva-onnx`.
- **Chuyển định dạng ngay trong stage** (trước probe), bằng Rust, theo `~/.cache/p177/scripts/korva_to_sherpa.py`:
  - `unicode_indexer.json` → `.bin` (int32 LE);
  - 10 file `voice_styles/*.json` → `voice.bin` (6 số int64 `[10,50,256,10,8,16]`, rồi ttl f32, rồi dp f32, theo thứ tự tên);
  - mỗi model có danh sách tên file riêng (các graph của Korva là fp32).
- 10 giọng; `quality` 16/5 bước. Anh chọn 16 sau khi nghe mẫu 5, 8 và 16 bước (thẻ 6f36ea40, 17/12). Supertonic 3 đọc thay (câu không phải vi/en) thì vẫn 8 bước.
- **Dùng chung với VieNeu:** catalog, thành phần, cài/gỡ, lease, `resolve`, settings, thẻ giấy phép, UI.
- **Test:** chuyển định dạng khớp từng byte với bản Python; probe; nghe kiểm 6 câu.

## 6. ZeroTTS (`feat/p177-zerotts`, cuối cùng): ước 4–6 ngày

- **Dùng lại của VieNeu:** `ort`, `npy.rs`, `tokenizers`, codec MOSS stream, khuôn lấy mẫu, cài/catalog/UI/lease/`resolve`.
- **Phần riêng:**
  - `text_norm/vi_normalizer.py` (620 dòng), `chunking.py`;
  - tokenizer BPE 8192 + thẻ `<en>`/`<vi>`;
  - vòng `text_encoder` → `prefix_step` (KV dạng packed) → `local_frame_decode` (trả `is_eoa`, `codes`; xác minh việc lấy mẫu nằm trong hay ngoài graph);
  - giọng (`voices/*/voice.bin`, `null_voice_emb.npy`).
- Test vàng theo cùng khuôn §3 với venv `~/.cache/p177/venvs/zerotts`.

## 7. Ngoài phạm vi

- Nhân bản giọng (cần encode, speaker encoder, denoiser).
- GPU.
- Mọi thay đổi Supertonic, kể cả tách câu theo ngôn ngữ.
- Thẻ cảm xúc của VieNeu.
- VieNeu v3 Nano.
- Đồng bộ Android (PM lên lịch riêng).

## 8. Báo cáo

Báo PM qua `send_to_session` khi plan được APPROVE (kèm đường dẫn plan) và khi branch VieNeu sẵn sàng review. Không merge, push hay deploy.
