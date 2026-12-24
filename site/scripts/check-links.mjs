// Checks dist/ after a build: every internal link and asset resolves (with its
// #fragment, when it has one), and nothing is loaded from another origin.
//   npm run check                          for a build with the base path /
//   BASE_PATH=/vm-manager/ npm run check   for a build with /vm-manager/
import { readFileSync, readdirSync, statSync, existsSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { basePath } from "../base.mjs";

const DIST = join(dirname(fileURLToPath(import.meta.url)), "..", "dist");
const BASE = basePath();

const files = [];
(function walk(d) {
  for (const f of readdirSync(d)) {
    const p = join(d, f);
    if (statSync(p).isDirectory()) walk(p);
    else if (p.endsWith(".html")) files.push(p);
  }
})(DIST);

const ids = new Map();
const idsOf = (file) => {
  if (!ids.has(file)) ids.set(file, new Set([...readFileSync(file, "utf8").matchAll(/\sid="([^"]+)"/g)].map((m) => m[1])));
  return ids.get(file);
};

const problems = [];
let checked = 0;
for (const file of files) {
  const html = readFileSync(file, "utf8");
  const rel = file.slice(DIST.length);
  // What a browser loads by itself: scripts, styles, icons, media, images, frames.
  for (const m of html.matchAll(/<(script|link|img|video|source|iframe|audio)\b[^>]*?\s(src|href|poster)="([^"]*)"/g)) {
    if (/^(https?:)?\/\//.test(m[3])) problems.push(`${rel}: loads ${m[3]} from another origin`);
  }
  for (const m of html.matchAll(/\s(?:href|src|poster)="([^"]*)"/g)) {
    const url = m[1].replace(/&amp;/g, "&");
    if (/^[a-z][a-z0-9+.-]*:/i.test(url) || url.startsWith("//")) continue;
    checked++;
    const [path, hash] = url.split("#");
    let target;
    if (path === "") target = file;
    else if (!path.startsWith(BASE)) {
      problems.push(`${rel}: ${url} is not under the base path ${BASE}`);
      continue;
    } else {
      target = join(DIST, decodeURIComponent(path.slice(BASE.length)));
      if (path.endsWith("/")) target = join(target, "index.html");
      if (!existsSync(target)) {
        problems.push(`${rel}: ${url} does not exist`);
        continue;
      }
    }
    if (hash && target.endsWith(".html") && !idsOf(target).has(decodeURIComponent(hash))) {
      problems.push(`${rel}: ${url} names no id on its page`);
    }
  }
}

// Check the guide's prose links even if a build drops one or links only
// to a page. The general check above verifies the id on the linked page.
function guideLink(page, label, fragment, samePage = false) {
  const html = readFileSync(join(DIST, "docs/admin", page, "index.html"), "utf8");
  const article = html.match(/<article\b[^>]*>([\s\S]*?)<\/article>/)?.[1] ?? "";
  const found = [...article.matchAll(/<a href="([^"]+)">([^<]+)<\/a>/g)].some(([, href, text]) =>
    text === label && (samePage ? href === `#${fragment}` :
      href.startsWith(`${BASE}docs/admin/`) && href !== `${BASE}docs/admin/${page}/#${fragment}` &&
      href.endsWith(`/#${fragment}`)));
  if (!found) problems.push(`admin/${page}: expected "${label}" to link to #${fragment} ${samePage ? "on this page" : "on another guide page"}`);
}

guideLink("updating", "cold backup", "backing-up-and-restoring");
guideLink("updating", "verify sign-in and data", "verify-before-admitting-traffic");
guideLink("updating", "Storage", "storage");
guideLink("oidc", "Your company&#39;s own certificate authority", "your-companys-own-certificate-authority", true);

if (problems.length) {
  console.error(problems.join("\n"));
  console.error(`${problems.length} problems in ${files.length} pages.`);
  process.exit(1);
}
console.log(`${files.length} pages, ${checked} internal links and assets: every one resolves; nothing is loaded from another origin.`);
