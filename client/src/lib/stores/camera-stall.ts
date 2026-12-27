// Whose camera sends nothing right now, though it is on and we watch it: its tile says so over the
// last picture, which would look like a frozen face. The browser's backend tells it
// (`camera-stalled`), the apps' drawer writes it itself (native-camera-view.ts).

import { get, type Readable } from "svelte/store";
import { voiceServer } from "./channels.js";
import { scoped } from "./scoped.js";

export const camerasStalledOf = scoped<ReadonlySet<number>>(() => new Set());
/** Whose, in the call. */
export const camerasStalled: Readable<ReadonlySet<number>> = camerasStalledOf.at(voiceServer);

export function setCameraStalled(server: string, user: number, stalled: boolean): void {
  // Asked first: this comes with every picture, and an update that changes nothing still wakes every tile
  if (get(camerasStalledOf.peek(server)).has(user) === stalled) return;
  camerasStalledOf.of(server).update((s) => {
    const next = new Set(s);
    if (stalled) next.add(user);
    else next.delete(user);
    return next;
  });
}
