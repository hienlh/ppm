//! The `index.html` a new design starts with (TS `design-starter-template.ts`).
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}
const PAGE_STYLE: &str = "    :root {
      --accent: #4f46e5;
      --radius: 12px;
      --space: 24px;
    }
    * { box-sizing: border-box; }
    body {
      margin: 0;
      font-family: system-ui, -apple-system, \"Segoe UI\", sans-serif;
      color: #111827;
      background: #f9fafb;
    }
    main {
      max-width: 960px;
      margin: 0 auto;
      padding: calc(var(--space) * 3) var(--space);
    }
    h1 { margin: 0 0 var(--space); font-size: 2.5rem; }
    p { color: #4b5563; line-height: 1.6; }
    .button {
      display: inline-block;
      padding: 12px 20px;
      border-radius: var(--radius);
      background: var(--accent);
      color: #fff;
      text-decoration: none;
    }";
const SLIDES_STYLE: &str = "    :root {
      --accent: #4f46e5;
      --space: 64px;
    }
    * { box-sizing: border-box; }
    body {
      margin: 0;
      font-family: system-ui, -apple-system, \"Segoe UI\", sans-serif;
      background: #e5e7eb;
    }
    .slide {
      width: 1280px;
      height: 720px;
      margin: 0 auto 24px;
      padding: var(--space);
      background: #fff;
      overflow: hidden;
      display: flex;
      flex-direction: column;
      justify-content: center;
    }
    .slide h1 { margin: 0 0 24px; font-size: 64px; color: var(--accent); }
    .slide p { margin: 0; font-size: 28px; color: #4b5563; }";
pub fn html(kind: &str, title: &str, has_tokens: bool, system: &str) -> String {
    let t = escape(title);
    let tokens = if has_tokens { format!("  <link rel=\"stylesheet\" href=\"../systems/{system}/tokens.css\">\n") } else { String::new() };
    let slides = kind == "slides";
    let body = if slides {
        format!("  <section class=\"slide\">\n    <h1>{t}</h1>\n    <p>Describe the deck in the chat and the slides will appear here.</p>\n  </section>")
    } else {
        format!("  <main>\n    <h1>{t}</h1>\n    <p>Describe what you want in the chat and the design will appear here.</p>\n    <a class=\"button\" href=\"#\">Get started</a>\n  </main>")
    };
    let style = if slides { SLIDES_STYLE } else { PAGE_STYLE };
    format!("<!doctype html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"utf-8\">\n  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n  <title>{t}</title>\n{tokens}  <style>\n{style}\n  </style>\n</head>\n<body>\n{body}\n</body>\n</html>\n")
}

fn escape_title(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}
/// The page an app's showcase design starts with (`design-systems-showcase-template.ts`).
pub fn showcase_html(system: &serde_json::Value) -> String {
    let id = system["id"].as_str().unwrap_or("default");
    let title = escape_title(&format!("{} design system", system["label"].as_str().unwrap_or(id)));
    let tokens = if system["hasTokensCss"] == true { format!("  <link rel=\"stylesheet\" href=\"../systems/{id}/tokens.css\">\n") } else { String::new() };
    let hint = if system["platform"] == "mobile" { "Shown in the phone frame once the setup brief runs." } else { "" };
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"utf-8\">\n  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n  <title>{title}</title>\n{tokens}  <style>\n    :root {{ --accent: #4f46e5; --radius: 12px; --space: 24px; }}\n    * {{ box-sizing: border-box; }}\n    body {{ margin: 0; font-family: system-ui, -apple-system, \"Segoe UI\", sans-serif; color: #111827; background: #f9fafb; }}\n    main {{ max-width: 960px; margin: 0 auto; padding: calc(var(--space) * 3) var(--space); }}\n    h1 {{ margin: 0 0 var(--space); font-size: 2.25rem; }}\n    p {{ color: #4b5563; line-height: 1.6; }}\n  </style>\n</head>\n<body>\n  <main>\n    <h1>{title}</h1>\n    <p>Run \"Set up design system\" from this app's chat to build colours, type scale, spacing\n      and its real components here. {hint}</p>\n  </main>\n</body>\n</html>\n"
    )
}
