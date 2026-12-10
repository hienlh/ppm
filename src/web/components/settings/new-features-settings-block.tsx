/**
 * Top of Settings → Tools, for one visit: the new features that are one setting rather than tool
 * switches and were decided without the user (a new install's recommended answers, or a feature
 * left off after being put off too many times). Each says on or off and links to where it lives;
 * the tool-switch features carry their NEW marker on the switches below instead.
 */
import { openSettings } from "./open-settings";
import { useAssistantSettingsTab } from "./assistant-settings-tab-store";
import { featureIntroSettingsLink } from "@/lib/onboarding/feature-intros-client";
import type { NewFeatures } from "./use-new-features";
import { SectionHeader } from "./settings-rows";

export function NewFeaturesSettingsBlock({ features }: { features: NewFeatures["settings"] }) {
  if (features.length === 0) return null;
  return <section className="space-y-3" data-new-features-block="">
    <SectionHeader title="New features">
      Set when PPM was installed, or left off after you put them off three times. Change any of them where it lives.
    </SectionHeader>
    <ul className="divide-y divide-border rounded-lg border border-border">
      {features.map(({ intro, answer }) => {
        const link = featureIntroSettingsLink(intro);
        return <li key={intro.id} data-new-feature={intro.id} className="flex items-start gap-3 px-3 py-2.5">
          <div className="min-w-0 flex-1">
            <p className="text-sm">
              {intro.title}
              <span className="ml-2 rounded bg-primary px-1.5 py-0.5 text-[10px] font-semibold uppercase text-primary-foreground">New</span>
            </p>
            {link && link.category !== "tools" && (
              <button type="button" className="mt-0.5 text-xs text-primary hover:underline" onClick={() => {
                if (link.assistantTab) useAssistantSettingsTab.getState().setTab(link.assistantTab);
                openSettings(link.category);
              }}>
                {link.label.replace(/^Choose in /, "Change in ").replace(/ instead$/, "")}
              </button>
            )}
          </div>
          <span className={`shrink-0 text-xs font-medium ${answer === "on" ? "text-primary" : "text-text-secondary"}`}>
            {answer === "on" ? "On" : "Off"}
          </span>
        </li>;
      })}
    </ul>
  </section>;
}
