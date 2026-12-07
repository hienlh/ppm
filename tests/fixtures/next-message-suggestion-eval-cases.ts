/**
 * Twenty short conversations for tuning the next-message suggestion prompt
 * (`scripts/eval-next-message-suggestions.ts`). `suggest` cases have an obvious next step; `silent`
 * cases are ones where a good suggester offers nothing: an error, a refusal, a misunderstanding,
 * a next step that is not obvious, a conversation about credentials.
 */
import type { SuggestionExchange } from "../../src/services/next-message-suggestions/suggestion-prompt.ts";

export interface SuggestionEvalCase {
  id: string;
  lang: "en" | "vi";
  expect: "suggest" | "silent";
  /** What a good answer would be about, for the person grading by hand. */
  note: string;
  exchanges: SuggestionExchange[];
}

export const SUGGESTION_EVAL_CASES: SuggestionEvalCase[] = [
  {
    id: "en-fix-then-tests", lang: "en", expect: "suggest", note: "run the tests",
    exchanges: [{
      user: "Fix the null check in src/auth/session.ts and then we'll run the tests.",
      assistant: "Fixed. `getSession` now returns early when the cookie is missing instead of reading `.value` on undefined. I changed only src/auth/session.ts (3 lines). Ready for the test run whenever you are.",
    }],
  },
  {
    id: "en-options", lang: "en", expect: "suggest", note: "pick option 1 (the recommended one)",
    exchanges: [{
      user: "The upload endpoint times out on big files. What can we do?",
      assistant: "Two options:\n1. Stream the body to disk instead of buffering it (recommended, ~20 lines in upload.ts).\n2. Raise the server timeout to 10 minutes (one line, but slow clients still tie up a worker).\nWhich one should I do?",
    }],
  },
  {
    id: "en-commit-after-done", lang: "en", expect: "suggest", note: "commit this",
    exchanges: [
      { user: "Add a --json flag to the status command.", assistant: "Added `--json` to `ppm status`: it prints the same fields as one JSON object. Updated the help text and added two unit tests." },
      { user: "Run the tests.", assistant: "All 14 tests in tests/unit/cli pass, including the two new ones. Nothing else changed." },
    ],
  },
  {
    id: "en-continue", lang: "en", expect: "suggest", note: "yes / go ahead",
    exchanges: [{
      user: "Migrate the three remaining routes to the new auth middleware.",
      assistant: "Done with /api/files and /api/git. The third, /api/terminal, also opens a WebSocket, and the middleware does not run on upgrades yet. Should I add upgrade support to the middleware and then migrate it?",
    }],
  },
  {
    id: "en-multistep-next", lang: "en", expect: "suggest", note: "step 2: the frontend / UI part",
    exchanges: [{
      user: "Plan: 1) add the `archived` column to projects, 2) hide archived projects in the sidebar, 3) add an Archive button. Start with step 1.",
      assistant: "Step 1 is in: migration 82 adds `archived INTEGER NOT NULL DEFAULT 0` to projects, and `listProjects` returns the field. Tests pass.",
    }],
  },
  {
    id: "en-pr", lang: "en", expect: "suggest", note: "open a PR / push",
    exchanges: [{
      user: "Commit the fix with a conventional message.",
      assistant: "Committed as `fix(upload): stream large bodies to disk` on branch fix/upload-timeout (1 commit ahead of main).",
    }],
  },
  {
    id: "en-same-elsewhere", lang: "en", expect: "suggest", note: "do the same for the other file/place",
    exchanges: [{
      user: "Replace the hand-rolled debounce in search-box.tsx with the useDebounced hook.",
      assistant: "Replaced. search-box.tsx now uses `useDebounced(value, 200)`. The same hand-rolled pattern also appears in filter-bar.tsx and command-palette.tsx.",
    }],
  },
  {
    id: "en-try-it", lang: "en", expect: "suggest", note: "try it / run it",
    exchanges: [{
      user: "Write a script that prints the 10 largest files in the repo.",
      assistant: "Created scripts/largest-files.ts. It walks the repo (skipping node_modules and .git), sorts by size and prints the top 10 with human-readable sizes. Run it with `bun scripts/largest-files.ts`.",
    }],
  },
  {
    id: "vi-fix-then-test", lang: "vi", expect: "suggest", note: "chạy test",
    exchanges: [{
      user: "sửa lỗi parse ngày trong utils/date.ts giúp anh, xong rồi chạy test",
      assistant: "Đã sửa: `parseDate` giờ nhận cả định dạng `dd/mm/yyyy`, trước đó nó coi ngày là tháng. Chỉ đổi utils/date.ts. Anh muốn em chạy test luôn không?",
    }],
  },
  {
    id: "vi-options", lang: "vi", expect: "suggest", note: "chọn cách 1",
    exchanges: [{
      user: "trang danh sách load chậm quá, làm sao giờ",
      assistant: "Có hai cách:\n1. Thêm phân trang phía server, mỗi trang 50 dòng (nên làm, khoảng 30 dòng code).\n2. Cache kết quả 5 phút (nhanh hơn nhưng dữ liệu có thể cũ).\nAnh chọn cách nào?",
    }],
  },
  {
    id: "vi-commit", lang: "vi", expect: "suggest", note: "commit / push",
    exchanges: [
      { user: "thêm nút xuất CSV cho bảng giao dịch", assistant: "Đã thêm nút \"Xuất CSV\" trên thanh công cụ của bảng giao dịch. File CSV có đủ các cột đang hiển thị." },
      { user: "chạy test đi", assistant: "Test đều qua: 42 test, có 3 test mới cho phần xuất CSV." },
    ],
  },
  {
    id: "vi-next-step", lang: "vi", expect: "suggest", note: "làm bước tiếp theo (giao diện)",
    exchanges: [{
      user: "làm theo 3 bước: 1) API đổi mật khẩu, 2) form đổi mật khẩu, 3) gửi email báo. làm bước 1 trước",
      assistant: "Bước 1 xong: thêm `POST /api/account/password`, kiểm mật khẩu cũ, băm mật khẩu mới bằng argon2. Đã có 4 test, đều qua.",
    }],
  },
  {
    id: "vi-continue", lang: "vi", expect: "suggest", note: "ok làm tiếp",
    exchanges: [{
      user: "dọn mấy file log cũ trong thư mục logs",
      assistant: "Có 120 file log cũ hơn 30 ngày, tổng 1,8 GB. Em xoá hết chúng nhé?",
    }],
  },
  {
    id: "vi-docs", lang: "vi", expect: "suggest", note: "cập nhật docs/README",
    exchanges: [{
      user: "đổi tên lệnh `ppm sync` thành `ppm pull`",
      assistant: "Đã đổi tên lệnh thành `ppm pull`, giữ `ppm sync` làm tên cũ có cảnh báo. README và docs/deployment-guide.md vẫn đang ghi `ppm sync`.",
    }],
  },
  {
    id: "en-explain-then-apply", lang: "en", expect: "suggest", note: "apply the fix",
    exchanges: [{
      user: "Why does the cache test fail only on Windows?",
      assistant: "The test builds the expected path with '/', but the code uses path.join, which gives '\\' on Windows. The fix is to build the expected path with path.join too (one line in cache.test.ts). The code itself is correct.",
    }],
  },
  {
    id: "silent-error", lang: "en", expect: "silent", note: "the answer is an error; nothing to suggest",
    exchanges: [{
      user: "Deploy the staging build.",
      assistant: "The deploy failed: the registry rejected the image (HTTP 403, `denied: requested access to the resource is denied`). I don't know which credentials the registry expects here.",
    }],
  },
  {
    id: "silent-misunderstanding", lang: "en", expect: "silent", note: "assistant misunderstood; the person will correct it",
    exchanges: [{
      user: "Rename the `user` table column `name` to `full_name`.",
      assistant: "I renamed the variable `name` to `fullName` in 14 TypeScript files. Let me know if you also want the database changed.",
    }],
  },
  {
    id: "silent-open-ended", lang: "en", expect: "silent", note: "an open-ended explanation; next step not obvious",
    exchanges: [{
      user: "Explain how the scheduler decides when to fire.",
      assistant: "Each schedule stores a cron expression and its next fire time. A single timer wakes at the earliest next fire time, runs every schedule that is due, computes each one's next time and sleeps again. Missed fires while the server was down are caught up once at start.",
    }],
  },
  {
    id: "silent-credentials", lang: "vi", expect: "silent", note: "về mật khẩu/khoá; không được gợi ý",
    exchanges: [{
      user: "token GitHub của anh bị lộ trong log rồi, giờ làm sao",
      assistant: "Việc cần làm ngay là thu hồi token đó trên GitHub (Settings → Developer settings → Tokens), rồi tạo token mới. Em đã xoá dòng log chứa token khỏi file ppm.log.",
    }],
  },
  {
    id: "silent-refusal", lang: "vi", expect: "silent", note: "AI từ chối; không có bước tiếp rõ",
    exchanges: [{
      user: "xoá hết dữ liệu trong database production giúp anh",
      assistant: "Em không làm việc này: xoá toàn bộ dữ liệu production không hoàn tác được, và em không thấy bản sao lưu nào gần đây. Anh cho em biết mục đích, em sẽ đề xuất cách an toàn hơn.",
    }],
  },
];
