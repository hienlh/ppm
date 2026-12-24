# ppm/177 V3: the Python reference's text pipeline, for ppm-rs's `speech/tts/vieneu/text.rs` to match (plan 261216 §3.1).
# Run by hand in the reference venv (vieneu 3.8.7, sea-g2p 0.11.0), never from cargo:
#   <venv>/bin/python -I tests/fixtures/tts/gen_vieneu_text_golden.py tests/fixtures/tts/vieneu_text_golden.json \
#     <file with the six p177 sentences, one per line> <file with the 552-character paragraph>
#
# One deliberate difference from VieNeu: ppm-rs removes an inline emotion cue ("[cười]", "[sigh]", "<|emotion_2|>")
# instead of turning it into the emotion checkpoint's token, so the reference here is VieNeu's own pipeline run on the
# text with those cues removed (`strip_cues`, the rule ppm-rs implements). Text without a recognised cue goes through
# VieNeu's `normalize_to_chunks_v3_with_gaps` unchanged, which the script checks.
import sys, json, re, unicodedata
from importlib.metadata import version
import numpy as np
from vieneu_utils import phonemize_text as pt
from vieneu_utils import core_utils as cu

out_path, sentences_path, paragraph_path = sys.argv[1], sys.argv[2], sys.argv[3]
SENTENCES = [l.strip() for l in open(sentences_path, encoding="utf-8") if l.strip()]
PARAGRAPH = open(paragraph_path, encoding="utf-8").read().strip()
assert len(SENTENCES) == 6

LONG_COMMAS = (
    "Sáng nay em đã kiểm tra lại toàn bộ cấu hình của máy chủ, rà soát từng dịch vụ đang chạy, đối chiếu nhật ký lỗi "
    "của ba ngày gần nhất, ghi chú những chỗ còn thiếu tài liệu, rồi gửi bản tóm tắt cho anh trước giờ họp, để anh có "
    "thời gian xem và quyết định có cần dời lịch nâng cấp sang tuần sau hay không."
)
LONG_BARE = (
    "em đã chạy lại toàn bộ bộ kiểm thử trên máy mới và mọi thứ đều ổn nhưng phần đọc tệp lớn vẫn chậm hơn dự kiến "
    "nên em sẽ đo lại sau khi tắt bộ nhớ đệm vì có thể chính lớp đệm đó làm sai số liệu rồi em mới báo anh kết quả "
    "cuối cùng trước khi đóng nhiệm vụ này trong hệ thống quản lý công việc của nhóm"
)
LONG_NUMBER = (
    "kế hoạch kéo dài từ năm 2026 đến năm 2031 với ngân sách 1250000 đồng mỗi tháng cho mỗi người trong nhóm gồm "
    "mười hai người và có thể tăng thêm tùy theo tình hình thực tế của dự án ở từng giai đoạn mà ban điều hành đã "
    "thống nhất trong buổi họp đầu năm"
)

CASES = [
    ("empty", ""),
    ("punctuation-only", "...!!!"),
    ("whitespace-only", "   \n\n  \t "),
    ("p177-joined", " ".join(SENTENCES)),
    ("p177-lines", "\n".join(SENTENCES)),
    ("paragraph-552", PARAGRAPH),
    ("decimal-not-a-boundary", "Giá 3.5 triệu, hẹn 8.30 sáng mai nhé anh."),
    ("quoted-question", 'Có phải kiểu như: "Rồi sao nữa? Mình phải làm đến bao giờ?", đúng không anh?'),
    ("unbalanced-bracket", "Anh nói (chưa đóng ngoặc. Câu sau thì sao? Câu nữa đây."),
    ("abbreviations", "TP.HCM, UBND và PGS.TS Nguyễn Văn A đã họp v.v. rồi."),
    ("dates-numbers", "Ngày 16/12/2026 lúc 14h05, nhiệt độ -3,5°C, giá 1.250.000đ."),
    ("english-commands", "Mở file config.yaml rồi chạy npm install --save-dev typescript."),
    ("repeated-punctuation", "Thật sao?!?! Không thể nào... Ôi!!!"),
    ("long-commas", LONG_COMMAS),
    ("long-bare", LONG_BARE),
    ("long-number", LONG_NUMBER),
    ("short-title-merge", "Chương một.\nNội dung chương một rất dài và chi tiết, kể về một ngày mưa ở Hà Nội."),
    ("crlf-paragraphs", "Đoạn đầu tiên nói về việc cài đặt.\r\n\r\nĐoạn thứ hai nói về cấu hình.\r\nĐoạn ba: chạy thử."),
    ("emotion-vi", "Hay quá [cười] em làm xong rồi. [thở dài] Mệt thật."),
    ("emotion-en-and-token", "[chuckle] OK anh [sigh]. <|emotion_3|> Xin chào cả nhà."),
    ("unknown-bracket", "[ghi chú] đây là phần ghi chú cho bản phát hành."),
    ("cue-only", "[cười]"),
    ("url-email", "Gửi về thang@example.com hoặc xem https://ppm.example.com/docs nhé."),
    ("markdown", "**Lưu ý:** chạy `cargo test` trước khi `git push` lên nhánh chính."),
    ("units", "Ổ cứng còn 512 GB, RAM 64GB, mạng 1 Gbps."),
    ("roman-ordinal", "Thế kỷ XXI, chương III, lần thứ 2."),
    ("short-lines", "OK\nĐược\nVâng ạ"),
    ("ellipsis-char", "Để em xem… à, xong rồi."),
    ("nfd-input", unicodedata.normalize("NFD", "Tiếng Việt viết theo dạng tách dấu vẫn phải đọc đúng.")),
    ("nbsp-tab", "Xin chào\tanh, em là trợ lý."),
    ("no-final-punctuation", "em sẽ làm ngay bây giờ"),
    ("short-question", "Thế à?"),
    ("short-question-then-long", "Thế à? Vâng, em hiểu rồi ạ, để em làm tiếp phần còn lại nhé."),
    ("math-symbols", "Tỉ lệ 95% ± 2%, x² + y² = z²."),
    ("phone-time", "Gọi 0912 345 678 trước 17:45 nhé."),
    ("many-paragraphs-long", "\n".join([LONG_COMMAS, "Ngắn thôi.", LONG_BARE, PARAGRAPH])),
]

# The pure packing stage on its own, at other ceilings: no normaliser involved.
PACK_CASES = [
    (SENTENCES, 256),
    (SENTENCES, 64),
    ([LONG_BARE], 64),
    ([LONG_BARE], 100),
    ([LONG_COMMAS], 80),
    (["một hai ba bốn năm sáu bảy tám chín mười " * 6], 40),
    (["anh làm việc này trước khi em về sau đó cả hai cùng kiểm tra lại cho đến khi xong hết mọi thứ thì thôi"], 30),
    (["giá là <en>u s d</en> một trăm và <en>e u r</en> hai trăm cho mỗi gói trong tháng này"], 24),
    (["đội quân đã tiến lên phía trước để tiêu diệt sinh lực đối phương."], 56),
    (["Câu một.", "Câu hai ngắn.", "", "  ", "Câu ba dài hơn một chút để vượt trần."], 24),
]

SYLLABLE_EXTRA = [
    "", "...", "kɹiːˈeɪt", "kəmpjˈuːɾɚ", "ɹˈeɪdɪˌoʊ", "<en>sˈækaɪ</en> bˈaːɜw.", "kwˈaːɜ", "a1 b2 ,",
    "<|emotion_1|>.", "xin <|emotion_2|> tʃˈaːw2.", "ŋˈɯəj2 " * 30,
]

CUE_RE = re.compile(r"\[[^\]]+\]|<\|emotion_\d+\|>")


def strip_cues(text):
    """ppm-rs's rule: a cue VieNeu recognises becomes one space; any other bracketed span is left to the normaliser."""
    return CUE_RE.sub(lambda m: " " if pt._emotion_tag_token(m.group(0)) is not None else m.group(0), text)


normalizer = pt._get_normalizer()


def chunks_with_gaps(text, max_chars=256, min_chunk_chars=20):
    """`pt.normalize_to_chunks_v3_with_gaps` with `keep_cues` off (the cues are already gone)."""
    if not text:
        return [], [], [], []
    paras_raw, paras_norm = [], []
    for para in [p for p in pt.RE_NEWLINE_SPLIT.split(text) if p.strip()]:
        sentences = cu.split_into_sentences(para)
        if not sentences:
            continue
        paras_raw.append(sentences)
        paras_norm.append(normalizer.normalize_batch(sentences, punc_norm=False))
    chunks, gaps = [], []
    for sentences in paras_norm:
        para_chunks = cu.pack_sentences_into_chunks(sentences, max_chars=max_chars)
        if not para_chunks:
            continue
        if chunks:
            gaps.append("para")
        for j, ch in enumerate(para_chunks):
            if j > 0:
                gaps.append("sentence")
            chunks.append(ch)
    chunks = [pt.punc_norm(c) for c in chunks]
    gaps = [g if g == "para" else cu._classify_gap(chunks[i]) for i, g in enumerate(gaps)]
    chunks, gaps = pt._merge_short_chunks(chunks, gaps, min_chunk_chars)
    return paras_raw, paras_norm, chunks, gaps


cases = []
for name, text in CASES:
    stripped = strip_cues(text)
    paras_raw, paras_norm, chunks, gaps = chunks_with_gaps(stripped)
    if "[" not in text and "<|emotion_" not in text:
        assert (chunks, gaps) == tuple(map(list, pt.normalize_to_chunks_v3_with_gaps(text))), name
    phonemes = [pt.phonemize_text_with_emotions(c) for c in chunks]
    cases.append({
        "name": name, "text": text, "stripped": stripped, "sentences": paras_raw, "normalized": paras_norm,
        "chunks": chunks, "gaps": gaps, "silence": cu.gaps_to_silence(gaps), "phonemes": phonemes,
        "syllables": [cu.syllable_count(p) for p in phonemes],
        "max_frames": [int(cu.max_expected_frames(p)) for p in phonemes],
    })
    print(f"{name}: {len(chunks)} chunks {gaps}", file=sys.stderr)

pack = [{"sentences": s, "max_chars": m, "chunks": cu.pack_sentences_into_chunks(s, max_chars=m)} for s, m in PACK_CASES]
syllables = [{"phonemes": p, "syllables": cu.syllable_count(p), "max_frames": int(cu.max_expected_frames(p))} for p in SYLLABLE_EXTRA]

# Audio helpers on signals both sides compute from the same formula (float64, then float32).
SR = 8000


def tone(n, amp, start=0):
    return (amp * np.sin(2 * np.pi * 220 * np.arange(start, start + n) / SR)).astype(np.float32)


SIGNALS = {
    "speech": np.concatenate([np.zeros(1000, np.float32), tone(3000, 0.3), tone(1000, 0.001), np.zeros(1000, np.float32)]),
    "tone": tone(2400, 0.5),
    "silent": np.zeros(800, np.float32),
    "tiny": tone(50, 0.5),
    "empty": np.zeros(0, np.float32),
}
audio = {"sr": SR, "edges": {}, "trim": {}, "pads": [], "join": None}
for name, wav in SIGNALS.items():
    audio["edges"][name] = list(cu.edge_silence(wav, SR))
    audio["trim"][name] = [float(x) for x in cu.trim_and_fade(wav, SR)]
for a, b, p in [("speech", "tone", 0.5), ("silent", "speech", 0.3), ("tone", "tone", 0.7), ("speech", "speech", 0.0), ("tiny", "silent", 0.5)]:
    audio["pads"].append({"prev": a, "next": b, "pause": p, "pad": int(cu.pause_pad_samples(SIGNALS[a], SIGNALS[b], SR, p))})
joined = cu.join_audio_chunks([SIGNALS["speech"], SIGNALS["tone"], SIGNALS["silent"]], SR, silence_ps=[0.5, 0.3])
audio["join"] = {"chunks": ["speech", "tone", "silent"], "silence": [0.5, 0.3], "len": int(joined.size)}

# The babble guard on tone bursts both sides build alike: 100 ms of silence, then n bursts of `on` ms, `off` ms apart.
def bursts(n, on, off):
    parts = [np.zeros(800, np.float32)]
    for _ in range(n):
        parts.append((0.4 * np.sin(2 * np.pi * 220 * np.arange(on * 8) / 8000)).astype(np.float32))
        parts.append(np.zeros(off * 8, np.float32))
    return np.concatenate(parts)


BABBLE_CASES = [
    (1, 120, 200, "ɗˌyə6c.", 13, 8), (2, 120, 200, "ɗˌyə6c.", 13, 8), (1, 120, 200, "ɗˌyə6c.", 13, 12),
    (3, 100, 150, "vˈəŋ ˈaː6.", 18, 10), (2, 100, 30, "vˈəŋ ˈaː6.", 18, 10), (1, 20, 200, "ɗˌyə6c.", 13, 6),
    (4, 100, 150, "mˈo6t hˈaːj bˈaː bˈoɜn.", 40, 30), (2, 100, 150, "<|emotion_1|>.", 13, 12),
    (0, 100, 150, "ɗˌyə6c.", 13, 5), (3, 80, 100, "tʃˈaː2w ˈaɲ.", 15, 14), (2, 60, 70, "kwˈaːɜ.", 13, 9),
]
babble = []
for n, on, off, ph, cap, frames in BABBLE_CASES:
    wav = bursts(n, on, off)
    v = cu.babble_suspect(wav, 8000, ph, cap, frames)
    babble.append({"n": n, "on": on, "off": off, "phonemes": ph, "cap": cap, "frames": frames,
                   "bursts": int(cu.count_speech_bursts(wav, 8000)), "verdict": [bool(v[0]), int(v[1]), int(v[2]), int(v[3])]})

result = {
    "generator": {"vieneu": version("vieneu"), "sea-g2p": version("sea-g2p"), "numpy": np.__version__},
    "gap_silence": cu.V3_GAP_SILENCE, "cases": cases, "pack": pack, "syllables": syllables, "audio": audio, "babble": babble,
}
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(result, f, ensure_ascii=False, indent=1)
    f.write("\n")
