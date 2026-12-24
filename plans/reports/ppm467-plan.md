# ppm/467 — Hàng đợi việc nặng dùng chung, giữ chỗ theo GB

Nhánh `feat/ppm467-heavy-queue` (từ `b2d536b9a`), worktree `D:\ppm-wt\ppm467-heavy-queue`. Chỉ Rust (`ppm-server`); server TS 0.27 không đổi.

## Hiện trạng (đã đọc code)

- `memory_guard/heavy_gate.rs`: `is_heavy_command` (thuần, theo chữ của lệnh) → `HeavyCommandGate::check`: đo commit trống **một lần**; dưới sàn (`memory_block_free_gb`, mặc định 10) → từ chối ngay, chỉ dùng `memory_wait`. Trên sàn: nếu quét tiến trình thấy việc nặng đang chạy (hoặc lease 30 s) → chờ tối đa 5 phút rồi từ chối ("một việc nặng mỗi lúc").
- Chỉ đường Claude gọi gate (`chat/socket.rs` ~7533, 8117, 8276, 8331, 8381, 8416, 8462). **Codex không qua gate** dù lệnh Codex đã được đưa về PPM cho machine guard (`socket.rs` ~9952, `codex_guard_only`). Pex/affiliate-video chạy Codex thì lọt hoàn toàn.
- Lease 30 s rồi giao cho quét tiến trình: việc chưa kịp hiện tiến trình, hoặc tiến trình không khớp regex (python whisper, tsc của hook) → chat sau thấy "trống".
- `docs/known-gotchas.md`: không có mục nào về heavy gate / memory_wait.

## Thiết kế

### 1. Phân loại lệnh → `HeavyJob { kind, estimate_gb, ramp_ms }`
- `heavy_gate.rs`: `is_heavy_segment` trả về `Option<HeavyKind>` thay vì bool (logic nhận dạng giữ nguyên; `is_heavy_command` = `.is_some()`, mọi test cũ giữ nguyên).
- Hàm mới `heavy_job_for(command, cwd) -> Option<HeavyJob>` (có đọc đĩa, chạy trong `spawn_blocking`): thay `is_heavy_command` ở mọi chỗ gọi trong `socket.rs`.
- Ước lượng (GB, ramp): tsc/vue-tsc 3; jest/vitest/mocha/ava 4; bun test 3; pytest 2; playwright/cypress 3; vite/next/webpack build 3; script npm test/build/typecheck/lint/e2e 4; cargo build/test 8; dotnet/mvn/gradle 4; docker run/build/compose 4; python ML 8 (whisper đo được 6,9). `--max-old-space-size=N` (trong lệnh hoặc `NODE_OPTIONS`) nâng ước lượng lên N/1024+0,5. Ramp 3 phút; cargo/docker/python ML 5 phút.

### 2. `git` có hook nặng (module mới `heavy_git_hooks.rs`)
- Lệnh: `git commit`, `cherry-pick`, `revert`, `merge`, `rebase`, `am` (pre-commit, commit-msg, prepare-commit-msg, pre-merge-commit, post-commit) và `git push` (pre-push). Đọc thư mục làm việc từ `cd X &&` / `git -C X` / cwd chat.
- Thư mục hook: `git rev-parse --git-path hooks` (theo `core.hooksPath`, worktree), dự phòng `.git/hooks`.
- Đọc: hook thường (từng dòng qua `is_heavy_command`); husky (stub trong `.husky/_` → `.husky/<hook>`); lefthook (`lefthook.yml|.yaml`, `.lefthook.yml`, `lefthook-local.yml` → các `run:` của hook đó); lint-staged (`package.json` "lint-staged", `.lintstagedrc*`).
- Không nặng khi: `--no-verify`/`-n` (commit/merge/push), `HUSKY=0` / `LEFTHOOK=0` đứng trước lệnh. Repo không có hook nặng → như cũ (test dòng 1042, 1100 vẫn "nhẹ"; thêm test cùng lệnh trong repo có `.husky/pre-commit` chứa `npx tsc --noEmit` → "nặng").
- Ước lượng = hook nặng nhất (hook chạy lần lượt).

### 3. python chạy model (module mới `heavy_python_ml.rs`)
- Đi qua `python|python3|py`, `uv run`, `poetry run`, `conda run`, `pipx run`.
- `-m <module>`: whisper, faster_whisper, whisperx, transformers, diffusers, demucs, spleeter, TTS, torch.distributed.run, accelerate, vllm, llama_cpp.
- CLI trực tiếp: whisper, faster-whisper, whisperx, insanely-fast-whisper, demucs, torchrun, accelerate launch, deepspeed.
- Script: tên chứa whisper|transcri|train|finetune|infer|diffus|demucs, **hoặc** 200 dòng đầu file (nếu đọc được) có `import torch|whisper|faster_whisper|transformers|diffusers|tensorflow|jax|onnxruntime`.
- Quét tiến trình (`is_heavy_process`) thêm các mẫu `-m whisper…`, `whisper(.exe)`, `torchrun`, `demucs`.

### 4. Hàng đợi + sổ giữ chỗ (module mới `heavy_queue.rs`, thay `GateState`)
- Một sổ trong server cho mọi chat, mọi dự án, cả Claude và Codex. Mỗi lease: session, project, provider, call id (tool_use_id / itemId), kind, ước lượng, lúc cho chạy, lệnh (đã qua vault scrubber, rút gọn).
- Phần "chưa ăn" của mỗi lease = ước lượng nếu còn chạy và chưa qua ramp, sau đó 0 (lúc đó RAM của nó đã nằm trong số đo commit trống → không trừ hai lần).
- Tiến trình nặng **ngoài sổ** (terminal, PPM khác, hook đã chạy, Codex khi guard tắt): nhớ lần đầu thấy theo pid; trong ramp thì giữ ước lượng theo kind. Ghép tham lam theo kind với lease đang ramp để không tính trùng.
- Cho chạy khi: `free_now − Σ chưa ăn − ước lượng mới ≥ sàn` (sàn = `memory_block_free_gb`; 0 = tắt phần GB) **và** số việc đang chạy < trần song song (xem câu hỏi 1).
- `free_now < sàn` → từ chối ngay như hiện nay, cùng thông điệp `memory_wait` (giữ nguyên hành vi).
- Không đủ chỗ: xếp FIFO toàn máy, đánh thức khi có lease nhả (Notify) + poll 15 s; chờ tối đa 5 phút (dưới timeout hook 600 s) rồi từ chối: nêu đang chờ sau việc gì, bảo gọi `memory_wait` với `sàn + ước lượng` GB rồi kết thúc lượt.
- Hàm quyết định thuần (đồng hồ, số đo, sổ là tham số) → test không cần máy thật.

### 5. Nhả chỗ
- Claude: `tool_result` của đúng `tool_use_id` (`socket.rs` ~8541). Lệnh `run_in_background`: giữ tới khi task nền báo xong (~7875/7896).
- Codex: `item/completed` của đúng `itemId` (~10126); gate thêm vào đường approval Codex trước `codex_guard_only`, chờ bất đồng bộ như `smart_waiting`.
- Chat chết / CLI thoát / lượt bị huỷ: guard RAII theo session trong vòng lặp chat (cạnh `GateCancelOnDrop`) nhả mọi lease của session. Thêm quét mỗi nhịp memory guard: lease của session không còn sống, hoặc quá 2 giờ, bị xoá.

### 6. Tool Assistant + mức bảo vệ
- `heavy_queue` (read-only, **direct**) trong `assistant/system-tools.json` + `system_tools.rs`: commit trống, sàn, đang chạy (chat, dự án, kind, GB, từ lúc, còn ramp), đang chờ (vị trí, đã chờ), tiến trình ngoài sổ. Lệnh đã scrub, ≤ 32 KiB (`bounded_json_32k`). Card: tên đọc được theo tiền tố `ppm-assistant` (đúng luật card).
- Setting mới theo luật bậc hiện có (`settings_ai_more.rs`): chặt hơn = direct, nới ra = card (`GUARD_WEAKER`). Không thêm đường nào cho chạy vượt hàng đợi.

## Test (viết trước, chạy trên Mac lane, một job mỗi lần)
- Phân loại: lệnh cũ giữ nguyên; git trong repo tạm có husky / lefthook / hook thường / lint-staged → nặng; `--no-verify`, `HUSKY=0`, repo không hook → nhẹ; python ML theo module, CLI, tên script, import; script python thường → nhẹ.
- Quyết định thuần: hai việc xin cùng lúc với 14 GB trống, sàn 10, mỗi việc 3 GB → việc 1 chạy, việc 2 chờ (đúng sự cố 24/12); qua ramp → việc 2 chạy; nhả sớm khi `tool_result`; dưới sàn → từ chối kèm memory_wait; FIFO; hết 5 phút → từ chối; tiến trình ngoài sổ trong ramp được tính, không tính trùng với lease.
- Tokio: hai `check` đồng thời trên một gate → đúng một cái qua; nhả lease đánh thức cái chờ; session chết nhả lease.
- Tool Assistant: dạng trả lời, scrub, giới hạn 32 KiB; bậc setting.
- Bộ lọc: `memory_guard`, `assistant::system_tools`, `assistant::settings_ai_more`; báo số test mỗi bộ lọc.

## Quyết định của QL (24/12 20:11)
1. Trần song song mặc định **1** (luật anh đã chốt). Setting `ai.heavy_max_parallel`: giảm = direct, tăng = card. Báo cáo cuối ghi cái giá: whisper dài chặn test khác (bị từ chối sau 5 phút).
2. Bảng GB như trên. Log mỗi lần nhả chỗ: ước lượng + commit đo được lúc đỉnh (mức trống thấp nhất trong lúc lease sống).
3. Gate cho Codex khi machine guard bật: đồng ý.

## Câu hỏi cho QL (đã trả lời ở trên)
1. Hiện gate cho **một việc nặng mỗi lúc** trên máy. Giữ chỗ theo GB cho phép chạy song song khi đủ RAM (vd. vitest 4 GB cạnh whisper chạy cả giờ). Đề xuất: trần song song mặc định **2** + kiểm GB; setting `ai.heavy_max_parallel` (giảm = direct, tăng/0 = card). Hay giữ trần 1 như luật "one heavy job at a time"? (Với trần 1, whisper chạy dài sẽ khiến mọi test khác bị từ chối sau 5 phút.)
2. Bảng ước lượng GB ở mục 1 có ổn không, hay QL muốn số khác cho tsc Nxsys FE (~1960 file)?
3. Gate cho cả Codex (chỉ khi lệnh Codex về PPM, tức machine guard bật — mặc định bật). Đồng ý?
