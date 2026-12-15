/**
 * When the place a lesson would be kept is full (12 learned rule lines per layer, 30 learned
 * memories per project), Save asks which lesson in force to retire (ppm/154 phase C). Each one
 * shows its effect line, so the weakest is easy to spot. Nothing shows while there is room.
 */
import { useEffect, useState } from "react";
import { cn } from "@/lib/utils";
import { fetchLessonRoom } from "@/lib/learn-api";
import type { LessonRoom, LessonTarget } from "../../../shared/learn-items";

/** The room for `target`, read again whenever the item or the target changes. */
export function useLessonRoom(itemId: string | undefined, target: LessonTarget, enabled: boolean): LessonRoom | null {
  const [room, setRoom] = useState<LessonRoom | null>(null);
  useEffect(() => {
    if (!itemId || !enabled) { setRoom(null); return; }
    let live = true;
    fetchLessonRoom(itemId, target).then((r) => { if (live) setRoom(r); }).catch(() => { if (live) setRoom(null); });
    return () => { live = false; };
  }, [itemId, target, enabled]);
  return room;
}

export function RoomPicker({ room, value, onChange, disabled }: {
  room: LessonRoom;
  value: string | null;
  onChange: (id: string) => void;
  disabled?: boolean;
}) {
  if (!room.full) return null;
  const choices = room.inForce.filter((i) => !i.locked);
  return (
    <fieldset className="flex flex-col gap-1 rounded-md border border-warning/40 bg-warning/5 p-2 text-xs" data-testid="lesson-room-picker">
      <legend className="px-1 text-text-primary">
        PPM already keeps {room.cap} learned {room.what} here. Tick one to remove so this one fits.
      </legend>
      {choices.length === 0 && <p className="text-text-3">Every one is locked. Unlock one in Learning first.</p>}
      {choices.map((i) => (
        <label
          key={i.id}
          className={cn("flex cursor-pointer items-start gap-2 rounded px-1 py-1 hover:bg-panel-2 max-md:min-h-11", value === i.id && "bg-panel-2")}
        >
          <input
            type="radio"
            name="lesson-room"
            className="mt-0.5"
            checked={value === i.id}
            disabled={disabled}
            onChange={() => onChange(i.id)}
            aria-label={i.lesson ?? i.id}
          />
          <span className="min-w-0 flex-1">
            <span className="block text-text-primary">{i.lesson}</span>
            <span className="block text-text-3" data-effect-line="">{i.effect?.line ?? "Not measured yet"}</span>
          </span>
        </label>
      ))}
    </fieldset>
  );
}
