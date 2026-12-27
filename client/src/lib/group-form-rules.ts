// The group form when two admins have one group open (1.18): whether it changed under the form, and
// the form's own changes put onto what it is now. A save sends the whole group, so a copy taken
// when the form opened would put back what the other one had just taken away.
//
// Pure, for group-form-rules.test.ts.

import type { GroupInfo } from "./types";

/** Whether nothing the form edits differs. */
export function sameGroup(a: GroupInfo, b: GroupInfo): boolean {
  return a.description === b.description && a.badge === b.badge && [...a.scopes].sort().join(" ") === [...b.scopes].sort().join(" ");
}

/** `now` with what `mine` changed since `before`. */
export function rebasedGroup(before: GroupInfo, mine: GroupInfo, now: GroupInfo): GroupInfo {
  const kept = now.scopes.filter((s) => mine.scopes.includes(s) || !before.scopes.includes(s));
  const added = mine.scopes.filter((s) => !before.scopes.includes(s));
  return {
    ...now,
    description: mine.description === before.description ? now.description : mine.description,
    badge: mine.badge === before.badge ? now.badge : mine.badge,
    scopes: [...new Set([...kept, ...added])].sort(),
  };
}
