/**
 * Settings → Tools' NEW markers: the features decided without the user — given their recommended
 * answer on a new install, or switched off because they were put off too many times. A feature
 * made of tool switches marks those switches; a feature that is one setting is listed with its
 * answer and a link to where it lives. They are marked for this visit, and the visit itself counts
 * as having seen them, so the next one shows no marker.
 */
import { useEffect, useState } from "react";
import { featureIntroById, type FeatureIntro, type FeatureIntroAnswer } from "../../../shared/feature-intros";
import type { PpmTool } from "../../../shared/ppm-tools";
import { fetchFeatureIntros, postFeatureIntroSeenInSettings } from "@/lib/onboarding/feature-intros-client";

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

export interface NewFeatures {
  /** The tool switches to mark NEW. */
  tools: ReadonlySet<PpmTool>;
  /** The features that are one setting, with the answer they were given. */
  settings: ReadonlyArray<{ intro: FeatureIntro; answer: FeatureIntroAnswer }>;
}

const NONE: NewFeatures = { tools: new Set(), settings: [] };

export function useNewFeatures(): NewFeatures {
  const [marked, setMarked] = useState<NewFeatures>(NONE);
  useEffect(() => {
    let alive = true;
    fetchFeatureIntros()
      .then((view) => {
        if (!alive || !view || view.newInSettings.length === 0) return;
        const intros = view.newInSettings.map(featureIntroById).filter((intro): intro is FeatureIntro => !!intro);
        setMarked({
          tools: new Set(intros.flatMap((intro) => intro.tools)),
          settings: intros
            .filter((intro) => (intro.setting || intro.uiPref) && view.newInSettingsAnswers[intro.id])
            .map((intro) => ({ intro, answer: view.newInSettingsAnswers[intro.id]! })),
        });
        for (const id of view.newInSettings) {
          postFeatureIntroSeenInSettings(id).catch((e) => console.warn(`Could not record that ${id} was seen: ${errorText(e)}`));
        }
      })
      .catch((e) => console.warn(`Could not load the new-feature markers: ${errorText(e)}`));
    return () => { alive = false; };
  }, []);
  return marked;
}
