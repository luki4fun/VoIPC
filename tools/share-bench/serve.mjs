// The share bench's asset server (lane_browser.sh): serves the scene files of one directory
// over HTTPS with CORS, so the sharer's page (on the relay's origin) can fetch them. It lives
// on its own port, which the lane's netem filter leaves unshaped.
//   node serve.mjs DIR PORT CERT KEY
import { createServer } from "node:https";
import { createReadStream, readFileSync, statSync } from "node:fs";
import { join, normalize } from "node:path";

const [dir, port, cert, key] = process.argv.slice(2);
const types = { ".webm": "video/webm", ".wav": "audio/wav", ".json": "application/json" };
createServer({ cert: readFileSync(cert), key: readFileSync(key) }, (req, res) => {
  const name = normalize(decodeURIComponent(new URL(req.url, "https://x").pathname)).replace(/^\/+/, "");
  const path = join(dir, name);
  let size = 0;
  try {
    if (name.includes("..")) throw new Error("no");
    size = statSync(path).size;
  } catch {
    res.writeHead(404, { "access-control-allow-origin": "*" });
    res.end();
    return;
  }
  const ext = name.slice(name.lastIndexOf("."));
  res.writeHead(200, {
    "access-control-allow-origin": "*",
    "content-type": types[ext] ?? "application/octet-stream",
    "content-length": size,
  });
  createReadStream(path).pipe(res);
}).listen(Number(port), "127.0.0.1");
