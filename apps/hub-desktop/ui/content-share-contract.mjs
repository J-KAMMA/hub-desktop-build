// social-post-limits.ts
var HUB_SOCIAL_POST_MAX_CHARACTERS = 500;

// hub-legacy-path.mjs
function withoutV2Prefix(path) {
  if (typeof path !== "string") return path;
  const match = /^\/v2(\/[^]*|[?#][^]*)?$/.exec(path);
  if (!match) return path;
  const rest = match[1] ?? "";
  return rest.startsWith("/") ? rest : `/${rest}`;
}

// research-workspace.ts
function researchDocumentHref(projectId, documentId, version) {
  return `/research/${encodeURIComponent(projectId)}?document=${encodeURIComponent(documentId)}&version=${version}`;
}

// research-git-browse.ts
function gitCommitOid(value) {
  return typeof value === "string" && (value.length === 40 || value.length === 64) && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(value);
}

// github-repository.ts
function parseGitHubRepositoryInput(input) {
  if (typeof input !== "string" || input.length > 180 || /[\s\u0000-\u001f\u007f-\u009f]/u.test(input)) return null;
  const name = input.startsWith("https://github.com/") ? input.slice(19) : input;
  const parts = name.split("/");
  if (parts.length !== 2) return null;
  const [owner, repo] = parts;
  if (!/^[a-z\d](?:[a-z\d-]{0,37}[a-z\d])?$/i.test(owner) || !/^[a-z\d_.-]{1,100}$/i.test(repo) || repo === "." || repo === "..") return null;
  const canonicalName = `${owner.toLowerCase()}/${repo.toLowerCase()}`;
  return { owner: owner.toLowerCase(), repo: repo.toLowerCase(), fullName: canonicalName, href: `https://github.com/${canonicalName}` };
}

// content-share.ts
var segment = (value) => value.length > 0 && value.length <= 240 && value !== "." && value !== ".." && !/[\s\p{Cc}\p{Surrogate}/\\]/u.test(value);
function githubReference(raw) {
  const match = raw.match(/^https:\/\/github\.com\/([^/]+\/[^/]+)(?:\/(issues|pull|commit)\/([^/]+))?$/);
  const repository = match && parseGitHubRepositoryInput(match[1]);
  if (!match || !repository || repository.href !== `https://github.com/${match[1]}`) return null;
  const reference = { kind: "github", href: raw, origin: "https://github.com" };
  if (!match[2]) return { ...reference, resource: "repository" };
  if (match[2] === "commit") return gitCommitOid(match[3]) ? { ...reference, resource: "commit", commit: match[3] } : null;
  const number = Number(match[3]);
  return /^[1-9][0-9]*$/.test(match[3]) && Number.isSafeInteger(number) ? { ...reference, resource: match[2] === "issues" ? "issue" : "pull_request", number } : null;
}
function contentShareReference(raw) {
  if (typeof raw !== "string" || raw.length > 2048 || /[\p{Cc}\p{Surrogate}]/u.test(raw)) return null;
  if (/^https?:\/\//.test(raw)) {
    try {
      const url = new URL(raw);
      if (url.href !== raw || url.origin.length > 512 || url.username || url.password || !(url.protocol === "https:" || url.protocol === "http:" && ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname))) return null;
      if (url.hostname === "github.com") return githubReference(raw);
      const reference = contentShareReference(url.pathname + url.search + url.hash);
      return reference && reference.kind !== "github" ? { ...reference, href: raw, origin: url.origin } : null;
    } catch {
      return null;
    }
  }
  const path = withoutV2Prefix(raw);
  const catalog = path.match(/^\/(posts|research)\/([A-Za-z0-9_-]{1,128})$/);
  if (catalog) return { kind: catalog[1] === "posts" ? "post" : "project", href: raw };
  const work = path.match(/^\/(articles|videos)\/([A-Za-z0-9_-]{1,128})$/);
  if (work) return { kind: work[1] === "articles" ? "article" : "video", href: raw };
  const music = path.match(/^\/music\/works\/([^/?#]+)$/) ?? path.match(/^\/music\?work=([^&#=]+)$/);
  if (music) {
    try {
      const id = decodeURIComponent(music[1]);
      return (/^[A-Za-z0-9_-]{1,128}$/.test(id) || /^music:[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i.test(id)) && encodeURIComponent(id) === music[1] ? { kind: "music", href: raw } : null;
    } catch {
      return null;
    }
  }
  const git = path.match(/^\/research\/(rp_[a-f0-9]{32})\?commit=([a-f0-9]+)(?:&base=([a-f0-9]+))?#git$/);
  if (git) {
    const commit = git[2], base = git[3];
    return gitCommitOid(commit) && (base === void 0 || gitCommitOid(base) && base.length === commit.length) ? { kind: "git", href: raw, commit, ...base === void 0 ? {} : { base } } : null;
  }
  const research = path.match(/^\/research\/([^/?#]+)\?document=([^&#]+)&version=([1-9][0-9]*)$/);
  if (!research) return null;
  try {
    const project = decodeURIComponent(research[1]), document = decodeURIComponent(research[2]), version = Number(research[3]);
    return segment(project) && segment(document) && Number.isSafeInteger(version) && withoutV2Prefix(researchDocumentHref(project, document, version)) === path ? { kind: "research", href: raw, version } : null;
  } catch {
    return null;
  }
}
function contentShareHref(raw) {
  const reference = contentShareReference(raw);
  return reference ? `/?social=post&feed=latest&share=${encodeURIComponent(reference.href)}#compose` : null;
}
function appendContentShare(body, raw, origin) {
  const reference = contentShareReference(raw), base = new URL(origin);
  if (!reference || !["http:", "https:"].includes(base.protocol) || base.origin !== origin) throw Error("content_share_invalid");
  if (body.length > HUB_SOCIAL_POST_MAX_CHARACTERS) throw Error("content_share_full");
  const href = new URL(reference.href, base).href;
  const sameLine = (line) => {
    const text = line.trim();
    if (text === href || text === reference.href) return true;
    try {
      const url = new URL(text);
      return url.origin === base.origin && new URL(withoutV2Prefix(url.pathname) + url.search + url.hash, base).href === href;
    } catch {
      return false;
    }
  };
  if (body.split(/\r?\n/).some(sameLine)) return body;
  const next = body + (body.length ? "\n\n" : "") + href;
  if (next.length > HUB_SOCIAL_POST_MAX_CHARACTERS) throw Error("content_share_full");
  return next;
}
export {
  appendContentShare,
  contentShareHref,
  contentShareReference,
  parseGitHubRepositoryInput
};
