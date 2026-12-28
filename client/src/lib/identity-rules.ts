// What is said when the key or the account behind a name changed: the toast's words, for one name or
// for several at once, and the line that stays in the conversation with them. The names are other
// people's and the relay's word, so they stand in quotes, cut, and never decide what is said.

/** `key`: a new encryption key. `guest`: not signed in as the account known by that name.
 *  `account`: another account goes by the name now. */
export type IdentityNews = "key" | "guest" | "account";

/** Names said one by one; the others are counted. */
const NAMES_SAID = 5;
/** A name and its tag (chat-rules.ts cuts a member's copy the same). */
const NAME_MOST = 37;

const quoted = (name: string) => `"${name.length > NAME_MOST ? `${name.slice(0, NAME_MOST)}…` : name}"`;

/** `"a"`, `"a" and "b"`, `"a", "b", "c", "d", "e" and 3 more`. */
function listed(names: readonly string[]): string {
  const said = names.slice(0, NAMES_SAID).map(quoted);
  const more = names.length - said.length;
  if (more > 0) return `${said.join(", ")} and ${more} more`;
  return said.length > 1 ? `${said.slice(0, -1).join(", ")} and ${said[said.length - 1]}` : said[0];
}

/** The toast about `names`, the newest first. */
export function identityWarning(news: IdentityNews, names: readonly string[]): string {
  const who = listed(names);
  const one = names.length === 1;
  switch (news) {
    case "guest":
      return one
        ? `Security warning: ${who} is not signed in as the account you know by that name. ` +
            `Ask them by phone or in person before you trust it.`
        : `Security warning: ${who} are not signed in as the accounts you know by those names. ` +
            `Ask them by phone or in person before you trust them.`;
    case "account":
      return one
        ? `Security warning: ${who} is another account now: the one you knew by that name was deleted, or this ` +
            `server gave the name to someone else. Ask them by phone or in person before you trust its messages.`
        : `Security warning: ${who} are other accounts now: the ones you knew by those names were deleted, or this ` +
            `server gave the names to someone else. Ask them by phone or in person before you trust their messages.`;
    case "key":
      return one
        ? `Security warning: ${who} has a new encryption key. A new device or a new install does that, and so ` +
            `does somebody else who uses the name. Ask them by phone or in person if it was them.`
        : `Security warning: ${who} have a new encryption key. A new device or a new install does that, and so ` +
            `does somebody else who uses the name. Ask them by phone or in person if it was them.`;
  }
}

/** The line in the conversation with them. */
export function identityLine(news: IdentityNews): string {
  switch (news) {
    case "guest":
      return "They came back without the account you know by this name. Ask them by phone or in person before you trust it.";
    case "account":
      return "Another account goes by this name now. Ask them by phone or in person before you trust its messages.";
    case "key":
      return "Their encryption key changed. Ask them by phone or in person if it was them.";
  }
}
