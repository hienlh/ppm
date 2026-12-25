//! The card check on titles and bodies taken from real manager cards: ones the user answered at once must pass, ones
//! the user had to ask back about must be refused for the reason that made them hard.
use super::*;
use serde_json::json;

fn card<'a>(kind: &'a str, title: &'a str, body: &'a str, options: &[&'a str], has_draft: bool) -> CardText<'a> {
    CardText { kind, title, body, option_labels: options.to_vec(), has_draft, ok_does: false }
}

fn refused(c: &CardText<'_>) -> Vec<String> {
    check(c).refuse
}

// ---- Cards the user answered within minutes, without a question: all must pass -----------------------------------

#[test]
fn quick_answer_cards_pass() {
    let cards = [
        card(
            "needs_decision",
            "Hạ ngưỡng RAM trống trước khi chạy test (đang là 10 GB)?",
            "Luật hiện tại (anh chọn ngày 09/12): một chat chỉ chạy test nặng khi máy còn **trên 10 GB** RAM trống, thiếu thì chờ.",
            &["Hạ xuống 6 GB", "Bỏ ngưỡng tới hết 15/12", "Giữ 10 GB"],
            false,
        ),
        card(
            "needs_decision",
            "Quyền GitHub: tài khoản AI \"nxsys-hal\" đang có quyền ghi vào repo DR",
            "**Vì sao hỏi:** khi rà bảo mật 2 PR tự cài HAL, em thấy tài khoản AI `nxsys-hal` đang có **quyền ghi** vào repo `nxsys-dr`.\n- Runbook DR ghi chỉ 3 admin được đụng repo này.",
            &["Gỡ quyền ghi của nxsys-hal ở nxsys-dr", "Giữ quyền như hiện tại"],
            false,
        ),
        card(
            "needs_decision",
            "PR #11672 (sửa 2 test FPS cũ làm CI master đỏ): đã xanh, xin OK merge develop",
            "[PR #11672](https://github.com/o/r/pull/11672) → develop, head `30390e8b5`. Em đã tự kiểm:\n- Chỉ đổi file test: 2 spec FPS và 1 dòng helper test.",
            &["Merge vào develop", "Chờ anh xem PR trước"],
            false,
        ),
        card(
            "needs_decision",
            "Bolt.new là gì: web nhờ AI viết app, \"chat Bolt\" là các đoạn anh gõ ở đó",
            "- **Bolt.new** là trang web của StackBlitz. Mình gõ yêu cầu cho AI, AI viết và chạy thử web app ngay trong trình duyệt.",
            &["Không nhớ/không dán key, bỏ qua", "Anh tự vào bolt.new xem lại"],
            false,
        ),
        card(
            "needs_decision",
            "Chờ anh `aws sso login` trên PC: đổi tool DB PPM sang RDS mới (#615) + xoá 24 bảng backup",
            "Anh đã OK cả 2 việc, chỉ còn thiếu phiên SSO trên PC:\n- **#615:** tạo user chỉ đọc trên 2 RDS mới và dr-db.\n- **#52:** xoá 24 bảng backup NX-2072, giữ bảng map.",
            &["Anh đã đăng nhập SSO", "Để sáng mai"],
            false,
        ),
    ];
    for c in &cards {
        assert_eq!(refused(c), Vec::<String>::new(), "{}", c.title);
    }
}

#[test]
fn titles_that_ask_pass_without_buttons() {
    for title in [
        "NX-7232 (Site ID) phải lên cùng NX-7222: em đưa lên staging?",
        "Nháp trả lời Andy về NX-7228: anh duyệt gửi",
        "Xin OK đăng comment duyệt cho Vincent trên NX-6820",
        "#508 mục 6/8: tailnet đang chờ Jim có chặn pilot HAL không",
        "Release 2.86.0: approve the hotfix branch",
    ] {
        let c = card("needs_decision", title, "8 quyết định để dựng máy pilot HAL, đây là một trong số đó.", &[], false);
        assert!(!refused(&c).iter().any(|f| f.starts_with("The title does not say")), "{title}");
    }
}

// ---- Cards the user had to ask back about ---------------------------------------------------------------------------

#[test]
fn a_status_title_with_no_buttons_is_refused() {
    let c = card("needs_decision", "Pex: cửa sổ WireGuard đang chặn team bấm chuột thử game", "Team không bấm được vào game.", &[], false);
    let found = refused(&c);
    assert_eq!(found.len(), 1);
    assert!(found[0].starts_with("The title does not say what the user is to do"));
}

#[test]
fn a_draft_says_what_to_do_by_itself() {
    let c = card("needs_decision", "Nháp trả lời bình luận tập 6 (bản tự nhiên hơn)", "Bản mới tự nhiên hơn.", &[], true);
    assert!(refused(&c).is_empty());
}

#[test]
fn a_long_title_is_refused_with_its_length() {
    let title = "[EN] NX-7228 vòng 4 (#11908): đã gần xong, còn 1 lỗi đỏ (P6/P9 vẫn tách, chưa lọc theo năm thuế), anh duyệt nháp?";
    let found = refused(&card("needs_decision", title, "Nháp request changes bên dưới.", &[], true));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains(&format!("{} characters", units(title))), "{}", found[0]);
    assert!(found[0].contains("keep it to 90"));
}

#[test]
fn ninety_characters_is_the_limit() {
    let at_limit = format!("Anh duyệt {}?", "x".repeat(TITLE_SOFT_MAX - "Anh duyệt ?".chars().count()));
    assert_eq!(units(&at_limit), TITLE_SOFT_MAX);
    assert!(refused(&card("urgent", &at_limit, "", &[], false)).is_empty());
    let over = format!("{at_limit}x");
    assert_eq!(refused(&card("urgent", &over, "", &[], false)).len(), 1);
}

#[test]
fn a_pointer_at_an_unexplained_option_is_refused() {
    let c = card(
        "needs_decision",
        "DR lần 3: failback chạy tay hay qua PR, anh chốt?",
        "Em khuyên cách B vì nhanh hơn và vẫn có người duyệt.",
        &["Làm theo đề xuất", "Giữ như cũ"],
        false,
    );
    let found = refused(&c);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("\"cách B\" points at something"), "{}", found[0]);
}

#[test]
fn a_pointer_the_card_explains_passes() {
    for body in [
        "**Cách B:** chạy tay từng bước, mỗi bước có người duyệt. Em khuyên cách B.",
        "Bước 2 xong: luật truy cập đã áp. Bước 3 là thêm profile.",
        "Câu trả lời của Thăng (câu 4 trong thread) đã rõ.",
        "Free 2.500 credit, mỗi câu 64 ký tự tốn 19 credit.",
    ] {
        let c = card("needs_decision", "Chọn cách làm failback DR?", body, &["Làm", "Chờ"], false);
        assert!(!refused(&c).iter().any(|f| f.contains("points at")), "{body}");
    }
    let named_by_a_button = card("needs_decision", "Chọn cách làm?", "Em khuyên cách A.", &["Cách A: chạy tay", "Cách B: qua PR"], false);
    assert!(refused(&named_by_a_button).is_empty());
}

#[test]
fn an_ordinary_word_is_not_taken_for_an_item_letter() {
    let c = card("needs_decision", "Anh chọn cách Anh muốn gửi?", "Theo cách anh nói hôm qua.", &[], false);
    assert!(refused(&c).is_empty());
}

#[test]
fn a_series_card_must_open_with_what_the_series_is_about() {
    let bare = card(
        "needs_decision",
        "#508 mục 6/8: tailnet đang chờ Jim có chặn pilot HAL không",
        "- Jim chưa trả lời về tailnet.\n- Nếu chặn thì dùng SSM.",
        &["Chờ Jim", "Dùng SSH"],
        false,
    );
    let found = refused(&bare);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("This is card 6/8 of a series"), "{}", found[0]);

    let alone = card(
        "needs_decision",
        "#508 mục 6/8: tailnet đang chờ Jim có chặn pilot HAL không",
        "8 quyết định để dựng máy pilot HAL trên máy DR; đây là quyết định về mạng.\n- Jim chưa trả lời.",
        &["Chờ Jim", "Dùng SSH"],
        false,
    );
    assert!(refused(&alone).is_empty());
}

#[test]
fn series_numbers_are_told_apart_from_dates() {
    assert_eq!(series_position("#508 mục 6/8: tailnet"), Some((6, 8)));
    assert_eq!(series_position("HAL (1/3): người duyệt plan?"), Some((1, 3)));
    assert_eq!(series_position("1/22 · #123 NX-6497: sửa 32 lượt AE?"), None, "no series form, and more than 20");
    assert_eq!(series_position("1/3: tách máy đọc ticket?"), Some((1, 3)));
    assert_eq!(series_position("[2/4] Terraform cho DR?"), Some((2, 4)));
    assert_eq!(series_position("Câu 5/25: quá dài để là một chuỗi"), None);
    assert_eq!(series_position("Q11/11 NX-5101 (Portal Login)"), Some((11, 11)));
    assert_eq!(series_position("EPS tháng 8: hạn HMRC 19/12, nháp nhắc"), None);
    assert_eq!(series_position("Đi London ngày 3/12 bằng tàu?"), None);
    assert_eq!(series_position("Việc chờ anh (1/7): pilot AI HAL"), Some((1, 7)));
    // A day and month at the start of a title, with or without a time, is never a series.
    assert_eq!(series_position("10/12 Deploy beta lên HIEN-PC, anh OK?"), None);
    assert_eq!(series_position("11/12 Gửi báo cáo tuần cho Thăng, anh duyệt?"), None);
    assert_eq!(series_position("10/12 14:30 họp với Jim, anh vào được không?"), None);
}

#[test]
fn a_title_starting_with_a_date_is_not_sent_back_as_a_series_card() {
    let c = card("needs_decision", "10/12 Deploy beta lên HIEN-PC, anh OK?", "- Bản beta.3 đã build xong.", &[], false);
    assert!(refused(&c).is_empty(), "{:?}", refused(&c));
}

#[test]
fn an_ok_that_says_what_it_does_is_enough() {
    let c = CardText { ok_does: true, ..card("needs_decision", "Merge PR #512 vào main", "CI xanh, đã review.", &[], false) };
    assert!(refused(&c).is_empty(), "{:?}", refused(&c));
    let args = json!({"kind": "needs_decision", "title": "Bật Full mode cho Assistant", "body": "Theo ý anh hôm qua.", "does": "Bật Full mode ngay."});
    assert_eq!(gate(args.as_object().unwrap(), "lint-ok-does", &json!({}), 1_000), Gate::File(None));
}

#[test]
fn a_step_that_opens_a_sentence_explains_itself() {
    let c = card("needs_decision", "Anh login giúp em được không?", "Bước 1 đã xong. Bước 2 cần anh login lại AWS SSO.", &[], false);
    assert!(refused(&c).is_empty(), "{:?}", refused(&c));
}

#[test]
fn only_decision_and_urgent_cards_are_checked() {
    let long = "x".repeat(110);
    for kind in ["done", "failed", "digest"] {
        assert_eq!(check(&card(kind, &long, "", &[], false)), Findings::default());
    }
}

#[test]
fn a_missing_recommendation_is_advice_never_a_refusal() {
    let c = card("needs_decision", "Chọn giọng đọc cho video?", "Có 4 giọng nam trầm.", &["Giọng 1", "Giọng 2"], false);
    let found = check(&c);
    assert!(found.refuse.is_empty());
    assert_eq!(found.advise.len(), 1);
    let with = card("needs_decision", "Chọn giọng đọc cho video?", "Em đề xuất giọng 2 vì giống mẫu nhất.", &["Giọng 1", "Giọng 2"], false);
    assert_eq!(check(&with), Findings::default());
}

// ---- The gate: refusal counting and the setting ---------------------------------------------------------------------

fn args(title: &str) -> Map<String, Value> {
    json!({"kind": "needs_decision", "title": title, "body": "Team không bấm được."}).as_object().unwrap().clone()
}

#[test]
fn the_third_try_in_a_row_is_filed_with_what_is_still_wrong() {
    let session = "lint-gate-third-try";
    let bad = args("Pex: cửa sổ WireGuard đang chặn team bấm chuột thử game");
    assert!(matches!(gate(&bad, session, &json!({}), 1_000), Gate::Refuse(t) if t.starts_with("Not filed: PPM's card check")));
    assert!(matches!(gate(&bad, session, &json!({}), 2_000), Gate::Refuse(_)));
    match gate(&bad, session, &json!({}), 3_000) {
        Gate::File(Some(note)) => {
            assert!(note.starts_with("Filed after PPM's card check refused your cards 2 times"), "{note}");
            assert!(note.contains("The title does not say"));
        }
        other => panic!("expected a filed card with a note, got {other:?}"),
    }
    // The count starts again after a card is filed.
    assert!(matches!(gate(&bad, session, &json!({}), 4_000), Gate::Refuse(_)));
}

#[test]
fn a_good_card_resets_the_count() {
    let session = "lint-gate-reset";
    let bad = args("Pex: cửa sổ WireGuard đang chặn team bấm chuột thử game");
    assert!(matches!(gate(&bad, session, &json!({}), 1_000), Gate::Refuse(_)));
    assert!(matches!(gate(&args("Anh mở khoá màn hình máy test giúp em?"), session, &json!({}), 2_000), Gate::File(None)));
    assert!(matches!(gate(&bad, session, &json!({}), 3_000), Gate::Refuse(_)));
    assert!(matches!(gate(&bad, session, &json!({}), 4_000), Gate::Refuse(_)));
}

#[test]
fn old_refusals_stop_counting() {
    let session = "lint-gate-old";
    let bad = args("Pex: cửa sổ WireGuard đang chặn team bấm chuột thử game");
    assert!(matches!(gate(&bad, session, &json!({}), 0), Gate::Refuse(_)));
    assert!(matches!(gate(&bad, session, &json!({}), 1), Gate::Refuse(_)));
    assert!(matches!(gate(&bad, session, &json!({}), REFUSAL_MEMORY_MS + 10), Gate::Refuse(_)));
}

#[test]
fn an_urgent_card_is_filed_at_once_with_what_to_fix() {
    let session = "lint-gate-urgent";
    let mut urgent = args("Prod DB đang chậm, em đang xem");
    urgent.insert("kind".into(), json!("urgent"));
    for at in [1_000, 2_000, 3_000] {
        match gate(&urgent, session, &json!({}), at) {
            Gate::File(Some(note)) => {
                assert!(note.starts_with("Shown to the user at once (an urgent card is never held back)"), "{note}");
                assert!(note.contains("The title does not say"), "{note}");
                assert!(note.contains("`report_update`"));
            }
            other => panic!("an urgent card must be filed, got {other:?}"),
        }
    }
    // It never counts towards a decision card's refusals.
    assert!(matches!(gate(&args("Pex: cửa sổ WireGuard đang chặn team bấm chuột thử game"), session, &json!({}), 4_000), Gate::Refuse(_)));
    let mut fine = args("Rollback bản 0.28.1 ngay?");
    fine.insert("kind".into(), json!("urgent"));
    assert_eq!(gate(&fine, session, &json!({}), 5_000), Gate::File(None));
}

#[test]
fn turning_the_setting_off_files_everything() {
    let bad = args("Pex: cửa sổ WireGuard đang chặn team bấm chuột thử game");
    assert_eq!(gate(&bad, "lint-gate-off", &json!({"card_lint": false}), 1_000), Gate::File(None));
    assert!(enabled(&json!({})));
    assert!(enabled(&json!({"card_lint": true})));
    assert!(!enabled(&json!({"card_lint": false})));
}
