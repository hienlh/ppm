/**
 * The pure half of the "PPM has new features" screen: where its switches start, and what Save
 * sends. Kept out of the component so it is testable without rendering.
 */
import type { FeatureIntro, FeatureIntroAnswers } from "../../../shared/feature-intros";

/** Every switch starts at the feature's recommended answer. */
export const switchesStartAt = (intros: readonly FeatureIntro[]): FeatureIntroAnswers =>
  Object.fromEntries(intros.map((intro) => [intro.id, intro.recommended]));

/**
 * What Save sends, and which rows cannot be chosen. Voice self-learning means nothing without
 * voice messages, so while voice messages are on the same screen and switched off its row is
 * disabled and left unanswered: the server asks it again once voice messages are turned on.
 */
export function answersToSave(intros: readonly FeatureIntro[], switches: FeatureIntroAnswers): {
  answers: FeatureIntroAnswers; blocked: ReadonlySet<string>;
} {
  const voice = intros.find((intro) => intro.setting === "voice_messages");
  const blocked = new Set<string>();
  if (voice && switches[voice.id] !== "on") {
    for (const intro of intros) if (intro.setting === "voice_self_learning") blocked.add(intro.id);
  }
  const answers: FeatureIntroAnswers = {};
  for (const intro of intros) {
    if (blocked.has(intro.id)) continue;
    answers[intro.id] = switches[intro.id] ?? intro.recommended;
  }
  return { answers, blocked };
}
