/**
 * The "Other" answer of one card in the set: the user's own words, and pictures if they want, sent
 * to the card's manager chat word for word. Pictures come in as the chat's composer takes them —
 * pasted, or chosen with the paperclip — scaled to the composer's size first, and travel as their
 * bytes: the server checks them and stores its own copy (it never takes a path from here).
 *
 * Typing or attaching makes this the card's answer, in place of a tile; clearing both takes it back.
 *
 * The mic answers by voice through the chat composer's voice flow: the transcript lands in the
 * field to be read and edited, and the reply goes as a voice message (`value.voice`). With "Read the
 * transcript before sending" off, a tidied transcript sends this card at once (`onSendNow`).
 */
import { useRef, useState, type ClipboardEvent, type KeyboardEvent, type ReactNode, type RefObject } from "react";
import { ArrowUp, Paperclip, X } from "@/lib/icons";
import { cn, randomId } from "@/lib/utils";
import { downscaleImage } from "@/lib/image-resize";
import { convertToWebImage, conversionKind } from "@/lib/image-convert";
import { MAX_REPLY_IMAGES, type ReplyImage } from "@/lib/decision-set/decision-set-model";
import { INLINE_IMAGE_LIMITS } from "@/lib/image-resize-limits";
import { QuestionOtherRow, questionInputClass, type QuestionTone } from "@/components/chat/question-form-parts";
import { SET_ICON_BUTTON } from "./decision-set-buttons";
import type { HeldVoice } from "@/lib/card-voice-reply";
import type { CardVoiceTarget } from "@/hooks/use-card-voice-reply";
import { CardVoiceCapture, HeldVoiceChip } from "../card-voice-reply-parts";

export interface ReplyValue {
  text: string;
  images: ReplyImage[];
  voice?: HeldVoice;
}

/** File → base64 without the `data:` prefix. */
function toBase64(file: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).replace(/^data:[^,]*,/, ""));
    reader.onerror = () => reject(reader.error ?? new Error("The picture could not be read."));
    reader.readAsDataURL(file);
  });
}

/** A picture ready to send, or why it cannot be. A TIFF (a Mac screenshot) is turned into a PNG first; a HEIC (an iPhone photo) is said so. */
async function readPicture(picked: File): Promise<ReplyImage | string> {
  let file = picked;
  if (conversionKind(picked)) {
    const converted = await convertToWebImage(picked);
    if ("message" in converted) return converted.message;
    file = converted.file;
  }
  if (!file.type.startsWith("image/")) return `${file.name} is not a picture.`;
  const scaled = await downscaleImage(file);
  // Unmeasured, it could be larger than the server takes: the composer sends such a file by path,
  // which a card reply does not do.
  if (scaled.kind === "asis") return `${file.name} could not be read. Try a PNG or JPEG.`;
  const data = await toBase64(scaled.file);
  // The server's ceiling, the same as an image sent inline from the composer.
  if (data.length > INLINE_IMAGE_LIMITS.maxBase64PerImage) return `${file.name} is too large even after scaling. Try a smaller picture.`;
  return { id: randomId(), name: file.name || "pasted image", data, mediaType: scaled.file.type };
}

export function DecisionReplyField({ value, onChange, tone, focused, onFocus, inputRef, onKeyDown, placeholder, disabled, voiceTarget, onSendNow, onSend, sendDisabled, attach = true, cap }: {
  value: ReplyValue;
  onChange: (next: ReplyValue) => void;
  tone: QuestionTone;
  focused: boolean;
  onFocus: () => void;
  inputRef: RefObject<HTMLTextAreaElement | null>;
  onKeyDown: (e: KeyboardEvent<HTMLTextAreaElement>) => void;
  placeholder: string;
  disabled?: boolean;
  /** The card the words answer; with none, no mic. */
  voiceTarget?: CardVoiceTarget | null;
  /** Sends this card's answer at once (a spoken answer with review off). */
  onSendNow?: (value: ReplyValue) => void;
  /** With it, a send button ends the row (the waiting inbox, where the words are sent from the field itself). */
  onSend?: () => void;
  sendDisabled?: boolean;
  /** False where the answer cannot carry pictures (a question's answer is words): no paperclip. */
  attach?: boolean;
  /** The key that focuses this field, on the row's badge. Left out: "O", the decision set's key. */
  cap?: string;
}) {
  const fileInput = useRef<HTMLInputElement>(null);
  const [error, setError] = useState<string | null>(null);
  // The latest value, for a picture that finishes reading after the user typed on.
  const latest = useRef(value);
  latest.current = value;
  // Pictures still being read: two quick pastes must not make room for more than five together.
  const reading = useRef(0);

  async function add(files: readonly File[]) {
    setError(null);
    const room = MAX_REPLY_IMAGES - latest.current.images.length - reading.current;
    if (room <= 0) { setError(`At most ${MAX_REPLY_IMAGES} pictures in one reply.`); return; }
    const taken = files.slice(0, room);
    reading.current += taken.length;
    const read = await Promise.all(taken.map(readPicture)).finally(() => { reading.current -= taken.length; });
    const images = read.filter((r): r is ReplyImage => typeof r !== "string");
    const problems = read.filter((r): r is string => typeof r === "string");
    if (files.length > room) problems.push(`Only ${MAX_REPLY_IMAGES} pictures fit in one reply.`);
    if (problems.length) setError(problems.join(" "));
    if (images.length) onChange({ ...latest.current, images: [...latest.current.images, ...images] });
  }

  function onPaste(e: ClipboardEvent<HTMLTextAreaElement>) {
    const files = [...e.clipboardData.files].filter((f) => f.type.startsWith("image/") || conversionKind(f));
    if (!files.length) return;
    e.preventDefault();
    void add(files);
  }

  const filled = value.text.trim().length > 0 || value.images.length > 0;
  const field = (mic: ReactNode, area: ReactNode) => (
    <QuestionOtherRow tone={tone} focused={focused} filled={filled} cap={cap}>
      <div className="flex min-w-0 flex-1 flex-col gap-1.5">
        {value.voice && (
          <HeldVoiceChip held={value.voice} projectName={voiceTarget?.projectName ?? null} disabled={disabled} onDrop={() => onChange({ text: value.text, images: value.images })} />
        )}
        <div className="flex min-w-0 items-start gap-1.5">
          <textarea
            ref={inputRef}
            rows={1}
            value={value.text}
            disabled={disabled}
            // Edited words keep their recording: reading and correcting the transcript is the review.
            onChange={(e) => onChange({ ...value, text: e.target.value })}
            onFocus={onFocus}
            onPaste={attach ? onPaste : undefined}
            onKeyDown={onKeyDown}
            placeholder={placeholder}
            aria-label="Your own answer, sent to the manager chat word for word"
            // Grows with the words up to about six lines, then scrolls.
            className={cn(questionInputClass(tone), "field-sizing-content max-h-36 min-h-7 resize-none leading-snug")}
            data-decision-reply=""
          />
          {mic}
          {attach && (
            <button
              type="button"
              onClick={() => fileInput.current?.click()}
              disabled={disabled || value.images.length >= MAX_REPLY_IMAGES}
              aria-label="Attach a picture"
              title="Attach a picture (or paste one)"
              className={SET_ICON_BUTTON}
              data-decision-attach=""
            >
              <Paperclip />
            </button>
          )}
          {onSend && (
            <button
              type="button"
              onClick={onSend}
              disabled={disabled || sendDisabled}
              aria-label="Send answer"
              title="Send answer"
              className={cn(SET_ICON_BUTTON, "bg-primary text-primary-foreground can-hover:enabled:hover:bg-primary/90 can-hover:enabled:hover:text-primary-foreground")}
              data-decision-send=""
            >
              <ArrowUp />
            </button>
          )}
          <input
            ref={fileInput}
            type="file"
            // HEIC is left out on purpose: iOS Safari hands a JPEG to a picker that does not list it.
            accept="image/png,image/jpeg,image/gif,image/webp,image/tiff,.tif,.tiff"
            multiple
            hidden
            onChange={(e) => { const files = [...(e.target.files ?? [])]; e.target.value = ""; void add(files); }}
          />
        </div>
        {value.images.length > 0 && (
          <ul className="flex flex-wrap gap-1.5" aria-label="Pictures in this reply" data-decision-reply-images="">
            {value.images.map((img) => (
              <li key={img.id} className="relative size-14 overflow-hidden rounded-md border border-border bg-panel-2">
                <img src={`data:${img.mediaType};base64,${img.data}`} alt={img.name} className="size-full object-cover" />
                <button
                  type="button"
                  onClick={() => onChange({ ...value, images: value.images.filter((i) => i.id !== img.id) })}
                  aria-label={`Remove ${img.name}`}
                  className="absolute right-0.5 top-0.5 grid size-6 place-items-center rounded-full bg-black/70 text-white max-md:size-[22px] [&_svg]:size-3.5"
                >
                  <X />
                </button>
              </li>
            ))}
          </ul>
        )}
        {area}
        {error && <p className="text-[11px] text-error-ink" role="alert">{error}</p>}
      </div>
    </QuestionOtherRow>
  );
  if (!voiceTarget) return field(null, null);
  return (
    <CardVoiceCapture
      target={voiceTarget}
      typed={value.text}
      hasImages={value.images.length > 0}
      disabled={disabled}
      onReady={({ text, ...held }, autoSend) => {
        const next = { text, images: [], voice: held };
        onChange(next);
        if (autoSend) onSendNow?.(next);
      }}
    >
      {({ mic, area }) => field(mic, area)}
    </CardVoiceCapture>
  );
}
