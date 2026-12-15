import { useSettingsStore } from "@/stores/settings-store";
/**
 * Maps a settings category to the component that fills the content pane.
 *
 * The only coupling point between the settings shell and the individual panes: adding a
 * category means adding an entry here plus one in `settings-categories.ts`, and neither the
 * rail, the stacked list, nor the window frame changes. Entries are lazy so opening Settings
 * does not pull every pane's dependencies (charts, editors, cron pickers) into the bundle.
 */

import { Suspense } from "react";
import { lazyWithPreload, type PreloadableComponent } from "@/lib/lazy-with-preload";
import { Loader2 } from "@/lib/icons";
import { resolveSettingsCategory, settingsCategoryAvailable, type SettingsCategoryId } from "./settings-categories";

export const SECTIONS: Record<SettingsCategoryId, PreloadableComponent<object>> = {
  general: lazyWithPreload(() => import("./general-settings-section").then((m) => ({ default: m.GeneralSettingsSection }))),
  appearance: lazyWithPreload(() => import("./appearance-settings-section").then((m) => ({ default: m.AppearanceSettingsSection }))),
  "language-servers": lazyWithPreload(() => import("./language-servers-section").then((m) => ({ default: m.LanguageServersSection }))),
  "web-browser": lazyWithPreload(() => import("./web-browser-settings-section").then((m) => ({ default: m.WebBrowserSettingsSection }))),
  "remote-desktop": lazyWithPreload(() => import("./remote-desktop-settings-section").then((m) => ({ default: m.RemoteDesktopSettingsSection }))),
  "database-drivers": lazyWithPreload(() => import("./database-drivers-section").then((m) => ({ default: m.DatabaseDriversSection }))),
  "ai-provider": lazyWithPreload(() => import("./ai-settings-section").then((m) => ({ default: m.AISettingsSection }))),
  tools: lazyWithPreload(() => import("./tools-settings-section").then((m) => ({ default: m.ToolsSettingsSection }))),
  memory: lazyWithPreload(() => import("./memory-settings-section").then((m) => ({ default: m.MemorySettingsSection }))),
  journal: lazyWithPreload(() => import("./journal-settings-section").then((m) => ({ default: m.JournalSettingsSection }))),
  overnight: lazyWithPreload(() => import("./overnight-settings-section").then((m) => ({ default: m.OvernightSettingsSection }))),
  accounts: lazyWithPreload(() => import("./accounts/accounts-settings-section").then((m) => ({ default: m.AccountsSettingsSection }))),
  assistant: lazyWithPreload(() => import("./assistant-settings-section").then((m) => ({ default: m.AssistantSettingsSection }))),
  vault: lazyWithPreload(() => import("./vault/vault-settings-section").then((m) => ({ default: m.VaultSettingsSection }))),
  approvals: lazyWithPreload(() => import("./remembered-approvals-section").then((m) => ({ default: m.RememberedApprovalsSection }))),
  design: lazyWithPreload(() => import("./design-settings-section").then((m) => ({ default: m.DesignSettingsSection }))),
  voice: lazyWithPreload(() => import("./voice-settings-section").then((m) => ({ default: m.VoiceSettingsSection }))),
  notifications: lazyWithPreload(() => import("./notifications-settings-section").then((m) => ({ default: m.NotificationsSettingsSection }))),
  jira: lazyWithPreload(() => import("./jira-watcher-section").then((m) => ({ default: m.JiraWatcherSection }))),
  extensions: lazyWithPreload(() => import("./extension-manager-section").then((m) => ({ default: m.ExtensionManagerSection }))),
  proxy: lazyWithPreload(() => import("./proxy-settings-section").then((m) => ({ default: m.ProxySettingsSection }))),
  "remote-access": lazyWithPreload(() => import("./remote-access/remote-access-settings-section").then((m) => ({ default: m.RemoteAccessSettingsSection }))),
  schedules: lazyWithPreload(() => import("./schedules/schedules-settings-section").then((m) => ({ default: m.SchedulesSettingsSection }))),
  shortcuts: lazyWithPreload(() => import("./keyboard-shortcuts-section").then((m) => ({ default: m.KeyboardShortcutsSection }))),
  files: lazyWithPreload(() => import("./files-settings-section").then((m) => ({ default: m.FilesSettingsSection }))),
  storage: lazyWithPreload(() => import("./storage-settings-section").then((m) => ({ default: m.StorageSettingsSection }))),
};

/** Load every pane's code, so that opening Settings shows its pane without a spinner. */
export function preloadSettingsSections(): Promise<unknown> {
  const minimalMode = useSettingsStore.getState().minimalMode;
  return Promise.all((Object.keys(SECTIONS) as SettingsCategoryId[])
    .filter((category) => settingsCategoryAvailable(category, minimalMode))
    .map((category) => SECTIONS[category].preload()));
}

export function SettingsSectionContent({ category }: { category: SettingsCategoryId }) {
  const minimalMode = useSettingsStore((s) => s.minimalMode);
  const Section = SECTIONS[resolveSettingsCategory(category, minimalMode)];
  return (
    <Suspense
      fallback={
        <div className="flex items-center justify-center py-12">
          <Loader2 className="size-5 animate-spin text-muted-foreground" />
        </div>
      }
    >
      <Section />
    </Suspense>
  );
}
