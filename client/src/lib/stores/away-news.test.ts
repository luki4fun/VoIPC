import { mock, test } from "node:test";
import assert from "node:assert/strict";
import { invoked, notified } from "./node-stores.mjs";

const { answered, cameLive, noteAwayNews } = await import("./away-news.ts");
const { setWindowFocused } = await import("./page-shown.ts");

(globalThis as any).__mayNotify = true;
const S = "relay.example:9987";
const dm = (name: string) => ({ server: S, kind: "dm" as const, name });
let clock = 10_000;
performance.now = () => clock;

/** What one read back shows and plays, once it has gone quiet. */
async function told(news: [ReturnType<typeof dm> | { server: string; kind: "channel"; name: string }, string][]): Promise<{ shown: any[]; sounds: number }> {
  notified().length = 0;
  invoked().length = 0;
  clock += 60_000;
  mock.timers.enable({ apis: ["setTimeout"] });
  for (const [i, [place, from]] of news.entries()) {
    noteAwayNews(place, from, `m${i}`);
    mock.timers.tick(500);
  }
  assert.equal(notified().length, 0, "nothing while the read still brings some");
  mock.timers.tick(5000);
  mock.timers.reset();
  await new Promise((r) => setTimeout(r, 5));
  return {
    shown: notified().filter((n: any) => n[0] === "show").map((n: any) => n[1]),
    sounds: invoked().filter((i: any) => i[0] === "play_notification_sound").length,
  };
}

test("what was read back is told once, with one sound, by how many and from whom", async () => {
  setWindowFocused(false);
  const { shown, sounds } = await told([[dm("anna#1234"), "anna#1234"], [dm("anna#1234"), "anna#1234"], [dm("ben#1234"), "ben#1234"]]);
  assert.equal(sounds, 1);
  assert.equal(shown.length, 1);
  assert.equal(shown[0].title, "While you were away");
  assert.equal(shown[0].body, "3 messages from anna, ben");
  assert.deepEqual(shown[0].extra, dm("ben#1234"), "a click opens the latest");
});

test("the next read starts its own count, and many names stay short", async () => {
  const one = await told([[{ server: S, kind: "channel", name: "general" }, "cem#1234"]]);
  assert.equal(one.shown[0].body, "1 message from cem");
  const many = await told(["a#0001", "b#0001", "c#0001", "d#0001", "e#0001"].map((n) => [dm(n), n]));
  assert.equal(many.shown[0].body, "5 messages from a, b, c and 2 others");
});

test("a message that comes live as well is told by that alone", async () => {
  notified().length = 0;
  invoked().length = 0;
  clock += 60_000;
  mock.timers.enable({ apis: ["setTimeout"] });
  // The relay's stored copy won the race to somebody who is here
  noteAwayNews(dm("anna#1234"), "anna#1234", "a");
  noteAwayNews(dm("ben#1234"), "ben#1234", "a");
  cameLive("anna#1234", "a");
  mock.timers.tick(5000);
  noteAwayNews(dm("anna#1234"), "anna#1234", "b");
  cameLive("anna#1234", "b");
  mock.timers.tick(5000);
  mock.timers.reset();
  await new Promise((r) => setTimeout(r, 5));
  const shown = notified().filter((n: any) => n[0] === "show").map((n: any) => n[1].body);
  assert.deepEqual(shown, ["1 message from ben"], "nobody else's under that id, and nothing at all for none");
  assert.equal(invoked().filter((i: any) => i[0] === "play_notification_sound").length, 1);
});

test("what we answered on another device is no news here (DEV-5)", async () => {
  notified().length = 0;
  clock += 60_000;
  mock.timers.enable({ apis: ["setTimeout"] });
  noteAwayNews(dm("anna#1234"), "anna#1234", "a");
  noteAwayNews(dm("anna#1234"), "anna#1234", "b");
  noteAwayNews({ server: S, kind: "channel", name: "anna#1234" }, "ben#1234", "c");
  answered(dm("anna#1234"));
  mock.timers.tick(5000);
  mock.timers.reset();
  await new Promise((r) => setTimeout(r, 5));
  const shown = notified().filter((n: any) => n[0] === "show").map((n: any) => n[1].body);
  assert.deepEqual(shown, ["1 message from ben"], "that conversation's alone");
});
