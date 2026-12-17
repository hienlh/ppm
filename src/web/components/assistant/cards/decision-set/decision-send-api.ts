/** The set's sends, over the cards' own routes (`lib/assistant-cards-api.ts`). */
import {
  cardRefusal, chooseAssistantCardOption, chooseAssistantCardOptions, okAssistantCard, replyToAssistantCard,
} from "@/lib/assistant-cards-api";
import type { DecisionSendApi } from "@/lib/decision-set/decision-set-send";
import { routeVoice } from "@/lib/card-voice-reply";
import { learnFromSentTranscript } from "@/lib/voice-learn-after-send";

export const decisionSendApi: DecisionSendApi = {
  ok: (id, sha, rev, confirmed) => okAssistantCard(id, sha, { rev, confirmed }),
  choose: (id, optionId, rev, confirmed) => chooseAssistantCardOption(id, optionId, { rev, confirmed }),
  chooseMany: (id, optionIds, rev, confirmed) => chooseAssistantCardOptions(id, optionIds, { rev, confirmed }),
  reply: async (id, text, confirmAge, images, voice, force = false) => {
    const sent = await replyToAssistantCard(id, text, force, images, { confirmAge, ...(voice ? { voice: routeVoice(voice) } : {}) });
    // A transcript the user corrected in the field teaches PPM the words, as the composer's does.
    if (voice) learnFromSentTranscript(sent.card.projectName, voice.shown, text, voice.raw);
    return sent;
  },
  refusal: cardRefusal,
};
