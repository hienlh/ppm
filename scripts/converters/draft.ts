import {decodeMessageBlocks,encodeMessageBlocks} from "../../src/shared/chat-message-blocks";
import {parseStoredVoiceDraft} from "../../src/shared/voice-draft";

const draft = await new Response(Bun.stdin.stream()).json();
const {content, turnRefs, replyTo} = decodeMessageBlocks(typeof draft.content === "string" ? draft.content : "");
process.stdout.write(JSON.stringify({
  content: encodeMessageBlocks(content.slice(0,50*1024), {turnRefs,replyTo}),
  voice: parseStoredVoiceDraft(draft.voice)
}));
