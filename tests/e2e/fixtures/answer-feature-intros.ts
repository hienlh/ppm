/**
 * Answers every "PPM has new features" question at fixture startup, so the suite decides what each
 * feature is rather than the app. Left unanswered, an install with no chat yet gives every feature
 * its recommended answer on its first app open (some of them "on", which changes the tools and
 * settings a suite sees), and an install with a chat gets the one new-features screen over what
 * the suite clicks.
 *
 * "off" by default: it writes the switches at the state an unanswered feature already has (its
 * tools off), so a suite's chats see exactly the tools they saw before the question existed.
 * Call it after the fixture's own `configService.set("ai", ...)`, which would replace the switches.
 * The imports are dynamic so the fixture's isolation guard runs before any service opens a database.
 */
export async function answerFeatureIntrosAtStartup(answer: "on" | "off" = "off"): Promise<void> {
  const { answerFeatureIntro } = await import("../../../src/services/feature-intros.service");
  const { FEATURE_INTROS } = await import("../../../src/shared/feature-intros");
  // Some answers ("telegram card desk", "agent org") load the Telegram bridge with a fire-and-forget
  // import. A fixture that imports the bridge right after then got the module half-evaluated under
  // Bun ("Cannot access 'assistantTelegramBridge' before initialization"); loaded whole first, every
  // later import finds it done.
  await import("../../../src/services/assistant-telegram/assistant-telegram.service");
  // PPM_FIXTURE_LEAVE_INTROS (comma-separated ids) keeps those questions unanswered, so a run can
  // show them on the "PPM has new features" screen. Only an install with a chat is asked: record
  // one before the app's first read, or that read gives them their recommended answers instead.
  const leave = new Set((process.env.PPM_FIXTURE_LEAVE_INTROS ?? "").split(",").map((s) => s.trim()).filter(Boolean));
  for (const intro of FEATURE_INTROS) {
    if (leave.has(intro.id)) continue;
    // Suggestions stay off whatever the suite answers: with them on, every scripted turn a suite
    // types would start a real Claude one-shot. A suite that tests them turns them on itself.
    const result = answerFeatureIntro(intro.id, intro.id === "next-message-suggestions-2026-12" ? "off" : answer);
    if (!result.ok) throw new Error(`Could not answer the feature introduction ${intro.id}`);
  }
}
