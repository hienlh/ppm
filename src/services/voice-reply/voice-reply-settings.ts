/**
 * The `voice_reply` config row: whether answers are read aloud, after which messages, in which
 * voice, how fast and at which quality. Validated by `normalizeVoiceReplyConfig`.
 */
import { configService } from "../config.service.ts";
import {
  normalizeVoiceReplyConfig, VOICE_REPLY_STEPS, type VoiceReplyConfig, type VoiceReplyPatch,
} from "../../shared/voice-reply-settings.ts";

export function readVoiceReplySettings(): VoiceReplyConfig {
  return normalizeVoiceReplyConfig(configService.get("voice_reply"));
}

/** Merges `patch` over the stored row and saves it; unknown or out-of-range values fall back. */
export function updateVoiceReplySettings(patch: VoiceReplyPatch): VoiceReplyConfig {
  const next = normalizeVoiceReplyConfig({ ...readVoiceReplySettings(), ...patch });
  configService.set("voice_reply", next);
  return next;
}

/** On only once somebody turned it on; not chosen yet counts as off. */
export function voiceRepliesEnabled(config: VoiceReplyConfig = readVoiceReplySettings()): boolean {
  return config.enabled === true;
}

export function voiceReplySteps(config: VoiceReplyConfig): number {
  return VOICE_REPLY_STEPS[config.quality];
}
