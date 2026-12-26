---
title: "ppm518-ai-shell-token"
description: "Shell của chat AI không còn cầm token đầy đủ: token hẹp theo chat (cách 1), rồi đưa bí mật ra khỏi DB, phiên đăng nhập theo thiết bị (cách 2)"
status: pending
priority: P1
effort: "~11 ngày (cách 1 ~4, cách 2 ~7)"
tags: [security, auth, cli, rust, web]
created: 2026-12-26
---

# ppm518: giữ token đầy đủ khỏi shell của chat AI

## Overview
- **Nguồn:** báo cáo `C:\Users\PC\ppm\plans\reports\261226-ppm518-ai-shell-token-scope.md`. Anh chọn "cách 1 rồi cách 2" (thẻ 82d24fe6).
- **Nhánh:** `feat/ppm518-ai-shell-token` tách từ 13f92143e, worktree `D:\ppm-wt\ppm518-ai-shell-token`. Không push, không merge. Rust chỉ build trên Mac, mỗi lượt Mac xin QL trước.
- **Không đụng:** `papers/target_shell.rs`, `accounts/claude_accounts.rs`.
- **Ba hạng credential sau khi xong:**
  - **phiên thiết bị** (trình duyệt, đăng nhập bằng mật khẩu): người dùng thật, được trả lời thẻ duyệt;
  - **service token** (CLI ở terminal của anh, extension): gọi API được, nhưng không trả lời thẻ, không đổi mật khẩu;
  - **chat token** (shell của chat AI): chỉ vào một danh sách route nhỏ.

## Goals
| # | Goal | Priority |
|---|------|----------|
| 1 | Shell của chat AI dùng `ppm` mà không cần, và không nhận, token chính | P1 |
| 2 | Đóng `ppm token`, `ppm init --password`, file mcp-config tạm, và chỗ machine guard bỏ sót Antigravity | P1 |
| 3 | Việc chat phải làm bằng CLI (ext, git worktree, design create) có tool MCP thay thế, kèm thẻ | P1 |
| 4 | Đọc DB không ra credential dùng được; mật khẩu web tách khỏi token | P1 |
| 5 | Chỉ phiên thiết bị mới trả lời được thẻ duyệt như "anh bấm" | P1 |

## Phases
| # | Phase | Status |
|---|-------|--------|
| 1 | [Phần 1 · Chat token cho shell AI](./phase-01-chat-cli-token.md) | Implemented, chờ build/test trên Mac |
| 2 | [Phần 1 · Đóng cửa CLI và guard](./phase-02-cli-doors-and-guards.md) | Implemented, chờ build/test trên Mac |
| 3 | [Phần 1 · Chặn lộ token hẹp](./phase-03-narrow-token-leaks.md) | Implemented, chờ build/test trên Mac |
| 4 | [Phần 1 · Tool MCP thay CLI, thẻ, instructions](./phase-04-mcp-replacements-and-cards.md) | Implemented, chờ build/test trên Mac |
| 5 | [Phần 2 · Kho bí mật và migration](./phase-05-credential-store-and-migration.md) | Pending |
| 6 | [Phần 2 · Đăng nhập và phiên thiết bị](./phase-06-login-and-device-sessions.md) | Pending |
| 7 | [Phần 2 · Service token cho CLI và extension](./phase-07-service-token-cli-and-extensions.md) | Pending |
| 8 | [Phần 2 · Thẻ duyệt chỉ nhận lần bấm của người](./phase-08-user-press-approvals.md) | Pending |
| 9 | [Phần 2 · Cấp lại khoá Console Host và phát hành](./phase-09-console-host-rekey-and-rollout.md) | Pending |

## Dependencies
- Phase 2–4 phụ thuộc phase 1. Phần 2 phụ thuộc phần 1 xong và xanh.
- Phase 6–8 phụ thuộc phase 5; phase 9 phụ thuộc 5–8.
- Crate mới cho phần 2 (kho khoá: `windows-sys` DPAPI nếu chưa có trong lock, `security-framework` trên macOS) cần QL duyệt trước. Hash mật khẩu dùng `scrypt` đã có sẵn.

## Success Criteria
- [ ] Test Rust: client chỉ có chat token bị từ chối ở mọi route ngoài danh sách cho phép, và ở socket chat khi trả lời thẻ.
- [ ] Test Rust: đọc DB (bảng `auth`) sau migration không ra giá trị nào dùng được làm Bearer.
- [ ] Test Rust: trả lời thẻ bằng service token hay chat token bị từ chối; phiên thiết bị được nhận.
- [ ] Anh vẫn: đăng nhập web, dùng CLI ở terminal, Telegram, extension, Console Host (sau khi cấp lại khoá).
- [ ] Mỗi setting hay tool mới có tool cho Assistant, ghi rõ mức bảo vệ (direct / card / never).
- [ ] Không còn giới hạn nào chỉ dựa vào `PPM_AI_CHAT`, trừ chỗ đã ghi rõ là "khuyên".

## Giới hạn nói trước
Chat AI vẫn chạy cùng user hệ điều hành. Trên Windows, tiến trình cùng user gọi được DPAPI, nên service token (phase 7) vẫn tới được tay một shell cố ý. Vì thế service token không trả lời được thẻ (phase 8). Ranh giới thật chỉ có ở cách 3 (cách ly ở mức OS), ngoài kế hoạch này.

<!-- slug: ppm518-ai-shell-token -->
