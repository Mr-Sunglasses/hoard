// A tiny fake Hugging Face with a few made-up repos.
import { createHash } from "node:crypto";
import { createServer, type ServerResponse } from "node:http";

const MB = 1024 * 1024;
const text = (value: string) => Buffer.from(value);
const weights = (size: number, seed: number) => Buffer.alloc(size, createHash("sha512").update(`${seed}`).digest());

const REPOS: Record<string, { files: Record<string, Buffer>; gated?: string; issues?: string[] }> = {
  "acme/tiny": {
    files: {
      "config.json": text("{}"),
      "tokenizer.json": text('{"a": 1}'),
      "model.safetensors": weights(3 * MB, 1),
      "pytorch_model.bin": weights(2 * MB, 2),
    },
    issues: ["pytorch_model.bin"],
  },
  "acme/chat-GGUF": {
    files: {
      "README.md": text("# Chat"),
      "chat-Q2_K.gguf": weights(MB, 3),
      "chat-Q4_K_M.gguf": weights(2 * MB, 4),
      "chat-Q8_0.gguf": weights(4 * MB, 5),
    },
  },
  "acme/slow": { files: { "config.json": text("{}"), "model.safetensors": weights(8 * MB, 6) } },
  "acme/gated": { files: { "config.json": text("{}") }, gated: "manual" },
};

/** Changes the tests make: GET /_test/publish, /_test/remove, /_test/bring-back. /_test/message is the last notification. */
const DIARY = "acme/diary";
/** acme/atlas always has three versions. */
const ATLAS = "acme/atlas";
const atlas = (edition: number) => ({
  files: { "config.json": text(`{"edition": ${edition}}`), "model.safetensors": weights(edition * MB, 20 + edition) },
});
REPOS[ATLAS] = atlas(3);
const commitOf = (n: number) => String(n).repeat(40);

/** The number of the commit a revision means; a branch is at the latest. */
function commitNumber(id: string, revision: string) {
  const newest = id === DIARY ? latest : id === ATLAS ? 3 : 1;
  return /^(\d)\1{39}$/.test(revision) ? Number(revision[0]) : newest;
}
const versionOf = (id: string, revision: string) =>
  id === ATLAS ? atlas(commitNumber(id, revision)) : REPOS[id]!;

const diary = (day: number) => ({
  files: {
    "README.md": text("# Diary"),
    "model.safetensors": weights(2 * MB, 10 + day),
    ...(day === 1 && { "old.json": text("{}") }),
  },
});
REPOS[DIARY] = diary(1);
let latest = 1;
let removed = false;
let message: unknown = null;
const TEST_ACTIONS: Record<string, () => void> = {
  publish: () => { REPOS[DIARY] = diary(++latest); },
  remove: () => { removed = true; },
  "bring-back": () => { removed = false; },
};

function info(id: string, revision = "main") {
  const { gated, issues } = REPOS[id]!;
  const { files } = versionOf(id, revision);
  return {
    id,
    sha: commitOf(commitNumber(id, revision)),
    gated: gated ?? false,
    pipeline_tag: "text-generation",
    downloads: 4610,
    likes: 7,
    lastModified: "2026-01-01T00:00:00.000Z",
    cardData: { license: "mit" },
    securityRepoStatus: { scansDone: true, filesWithIssues: (issues ?? []).map((path) => ({ path, level: "unsafe" })) },
    siblings: Object.entries(files).map(([path, data]) => ({
      rfilename: path,
      size: data.length,
      blobId: createHash("sha1").update(`blob ${data.length}\0`).update(data).digest("hex"),
      ...(data.length >= MB && { lfs: { size: data.length, sha256: createHash("sha256").update(data).digest("hex") } }),
    })),
  };
}

/** About 2 MB/s, so there's time to press Stop. */
async function sendSlowly(response: ServerResponse, data: Buffer) {
  for (let at = 0; at < data.length && !response.destroyed; at += MB / 8) {
    response.write(data.subarray(at, at + MB / 8));
    await new Promise((resolve) => setTimeout(resolve, 60));
  }
  response.end();
}

createServer((request, response) => {
  const url = new URL(request.url!, "http://hub");
  const json = (status: number, body: unknown) => {
    response.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify(body));
  };

  const [, action] = url.pathname.match(/^\/_test\/(.+)$/) ?? [];
  if (action === "message") return json(200, message);
  if (url.pathname === "/hook/secret") {
    let body = "";
    request.on("data", (chunk) => { body += chunk; });
    request.on("end", () => { message = JSON.parse(body); json(200, {}); });
    return;
  }
  if (action) {
    TEST_ACTIONS[action]!();
    return json(200, {});
  }
  if (url.pathname === "/api/whoami-v2") {
    if (request.headers.authorization !== `Bearer hf_${"good".repeat(6)}`) return json(401, {});
    return json(200, { name: "ada", auth: { accessToken: { displayName: "nas", role: "write" } } });
  }
  if (url.pathname === "/api/models") {
    const query = url.searchParams.get("search") ?? "";
    if (query === "outage") return json(503, {});
    return json(200, Object.keys(REPOS).filter((id) => id.includes(query)).map((id) => info(id)));
  }
  const [, repo, what] = url.pathname.match(/^\/api\/models\/([^/]+\/[^/]+)\/(refs|commits)/) ?? [];
  if (repo && what === "refs") return json(200, { branches: [{ name: "main" }], tags: [], converts: [] });
  if (repo) {
    const numbers = Array.from({ length: commitNumber(repo, "main") }, (_, i) => i + 1).reverse();
    return json(200, numbers.map((n) => ({ id: commitOf(n), title: `Edition ${n}`, date: `2026-01-0${n}T00:00:00.000Z` })));
  }
  const [, model, revision] = url.pathname.match(/^\/api\/models\/([^/]+\/[^/]+)(?:\/revision\/([^/]+))?/) ?? [];
  if (model) {
    if (REPOS[model] && !(model === DIARY && removed)) return json(200, info(model, revision));
    response.setHeader("x-error-message", "Invalid username or password.");
    return json(401, {});
  }

  const [, id = "", at = "", path = ""] = url.pathname.match(/^\/([^/]+\/[^/]+)\/resolve\/([^/]+)\/(.+)$/) ?? [];
  const files: Record<string, Buffer> = REPOS[id] ? versionOf(id, at).files : {};
  const data = files[path];
  if (!data) return json(404, {});
  const from = Number(request.headers.range?.match(/^bytes=(\d+)-$/)?.[1] ?? 0);
  response.writeHead(from ? 206 : 200, {
    "content-length": data.length - from,
    ...(from && { "content-range": `bytes ${from}-${data.length - 1}/${data.length}` }),
  });
  if (id === "acme/slow") return void sendSlowly(response, data.subarray(from));
  response.end(data.subarray(from));
}).listen(Number(process.env.PORT), "127.0.0.1");
