/**
 * The features of `FEATURE_INTROS` that are one setting rather than tool switches: what the
 * setting already says (a value chosen in Settings settles the question) and how an answer is
 * written to it. Used by `feature-intros.service.ts`.
 */
import { configService } from "./config.service.ts";
import { parseWebBrowserSettings } from "../shared/web-browser-settings.ts";
import { createLogger } from "./logger.ts";
import type { PPMBotConfig } from "../types/config.ts";
import { getAssistantSettings, writeAssistantPermissionMode, writeAssistantSettingsTools } from "./assistant/assistant-settings.service.ts";
import { readVoiceSettings, updateVoiceSettings } from "./voice-message/voice-settings.ts";
import { readVoiceReplySettings, updateVoiceReplySettings } from "./voice-reply/voice-reply-settings.ts";
import { rememberedApprovals } from "./remembered-approvals/remembered-approvals.service.ts";
import { orgEnabledChoice, setOrgEnabled } from "./org/org-settings.ts";
import type { FeatureIntroAnswer, FeatureIntroSetting } from "../shared/feature-intros.ts";
import { resolveSuggestionSettings } from "../shared/next-message-suggestions.ts";

const log = createLogger("feature-intros");

/** What a setting already chosen says for its feature; null while it is not chosen. */
export function answerFromSetting(setting: FeatureIntroSetting): FeatureIntroAnswer | null {
  switch (setting) {
    case "assistant_permission_mode": {
      const mode = getAssistantSettings().permission_mode;
      return mode === "full" ? "on" : mode === "ask" ? "off" : null;
    }
    case "voice_messages": {
      const enabled = readVoiceSettings().enabled;
      return enabled === true ? "on" : enabled === false ? "off" : null;
    }
    case "voice_self_learning": {
      const on = readVoiceSettings().self_learning;
      return on === true ? "on" : on === false ? "off" : null;
    }
    case "assistant_settings_tools": {
      const on = getAssistantSettings().settings_tools;
      return on === true ? "on" : on === false ? "off" : null;
    }
    case "remembered_approvals": {
      const on = configService.get("remembered_approvals")?.enabled;
      return on === true ? "on" : on === false ? "off" : null;
    }
    case "web_browser": {
      const enabled = parseWebBrowserSettings(configService.get("web_browser")).enabled;
      return enabled === true ? "on" : enabled === false ? "off" : null;
    }
    case "telegram_card_desk": {
      const on = (configService.get("clawbot") as Partial<PPMBotConfig> | undefined)?.card_desk;
      return on === true ? "on" : on === false ? "off" : null;
    }
    case "agent_org": {
      const enabled = orgEnabledChoice();
      return enabled === true ? "on" : enabled === false ? "off" : null;
    }
    case "smart_approvals": {
      const enabled = configService.get("smart_approvals")?.enabled;
      return enabled === true ? "on" : enabled === false ? "off" : null;
    }
    case "voice_replies": {
      const enabled = readVoiceReplySettings().enabled;
      return enabled === true ? "on" : enabled === false ? "off" : null;
    }
    case "next_message_suggestions": {
      // Only an explicit choice counts: the resolved default is "off" for every install.
      const enabled = configService.get("ai")?.next_message_suggestions?.enabled;
      return enabled === true ? "on" : enabled === false ? "off" : null;
    }
  }
}

/** Writes a setting-backed feature's answer; nothing else in the setting's group moves. */
export function writeSettingAnswer(setting: FeatureIntroSetting, answer: FeatureIntroAnswer): void {
  switch (setting) {
    case "assistant_permission_mode":
      writeAssistantPermissionMode(answer === "on" ? "full" : "ask");
      return;
    case "voice_messages":
      updateVoiceSettings({ enabled: answer === "on" });
      return;
    case "voice_self_learning":
      updateVoiceSettings({ selfLearning: answer === "on" });
      return;
    case "assistant_settings_tools":
      writeAssistantSettingsTools(answer === "on");
      return;
    case "remembered_approvals":
      rememberedApprovals.setEnabled(answer === "on");
      return;
    case "web_browser":
      configService.set("web_browser", { ...parseWebBrowserSettings(configService.get("web_browser")), enabled: answer === "on" });
      return;
    case "telegram_card_desk":
      configService.set("clawbot", { ...((configService.get("clawbot") as Partial<PPMBotConfig> | undefined) ?? {}), card_desk: answer === "on" } as PPMBotConfig);
      // A running bridge puts the desk up (or takes it down) now rather than at its next change.
      void import("./assistant-telegram/assistant-telegram.service.ts")
        .then(({ assistantTelegramBridge }) => assistantTelegramBridge.refreshCardDesk())
        .catch((e) => log.warn(`card desk not refreshed: ${(e as Error).message}`));
      return;
    case "agent_org":
      setOrgEnabled(answer === "on");
      return;
    case "smart_approvals":
      if (answer === "on") {
        void import("./smart-approval/smart-approvals-upgrade.ts")
          .then(({ applySmartApprovalsUpgrade }) => applySmartApprovalsUpgrade())
          .catch((e) => log.warn(`Smart approvals were not applied: ${(e as Error).message}`));
      }
      configService.set("smart_approvals", { enabled: answer === "on" });
      return;
    case "voice_replies":
      updateVoiceReplySettings({ enabled: answer === "on" });
      return;
    case "next_message_suggestions": {
      const ai = configService.get("ai");
      configService.set("ai", {
        ...ai,
        next_message_suggestions: resolveSuggestionSettings({ ...resolveSuggestionSettings(ai.next_message_suggestions), enabled: answer === "on" }),
      });
      return;
    }
  }
}
