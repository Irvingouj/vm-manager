// The documentation's search: an index built with the site (docs/search-index.json),
// loaded on first use and searched in the browser. No service is asked.
(function () {
  "use strict";
  var base = document.body.getAttribute("data-base") || "/";
  var input = document.getElementById("q");
  var box = document.getElementById("results");
  var status = document.getElementById("search-status");
  if (!input || !box || !status) return;
  var entries = null;
  var loading = null;
  var failed = false;
  var selected = -1;
  var current = null;

  async function load(cache) {
    var controller = new AbortController();
    var timer = setTimeout(function () { controller.abort(); }, 10000);
    try {
      var response = await fetch(base + "docs/search-index.json", { signal: controller.signal, cache: cache });
      if (!response.ok) throw new Error("Search index unavailable");
      var data = await response.json();
      if (!Array.isArray(data)) throw new Error("Invalid search index");
      entries = data.map(function (e) {
        if (!e || typeof e.p !== "string" || typeof e.h !== "string" || typeof e.t !== "string" ||
            typeof e.u !== "string" || !/^docs\/(?:[a-z0-9-]+\/)*(?:#[a-z0-9-]+)?$/.test(e.u)) {
          throw new Error("Invalid search entry");
        }
        return { e: e, title: (e.p + " " + e.h).toLowerCase(), text: e.t.toLowerCase() };
      });
    } catch {
      failed = true;
    } finally {
      clearTimeout(timer);
      loading = null;
    }
  }

  function escapeHtml(s) {
    return s.replace(/[&<>"']/g, function (c) {
      return { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c];
    });
  }

  function mark(s, terms) {
    var out = escapeHtml(s);
    terms.forEach(function (t) {
      var re = new RegExp("(" + escapeHtml(t).replace(/[.*+?^${}()|[\]\\]/g, "\\$&") + ")", "gi");
      out = out.replace(re, "<mark>$1</mark>");
    });
    return out;
  }

  function snippet(text, terms) {
    var lower = text.toLowerCase();
    var at = -1;
    for (var i = 0; i < terms.length && at < 0; i++) at = lower.indexOf(terms[i]);
    var start = Math.max(0, at - 50);
    var s = text.slice(start, start + 170);
    return (start > 0 ? "… " : "") + s + (start + 170 < text.length ? " …" : "");
  }

  function search(q) {
    var terms = q.toLowerCase().split(/\s+/).filter(Boolean);
    if (!terms.length) return [];
    var found = [];
    entries.forEach(function (x) {
      var score = 0;
      for (var i = 0; i < terms.length; i++) {
        var t = terms[i];
        var inTitle = x.title.indexOf(t) >= 0;
        var inText = x.text.indexOf(t) >= 0;
        if (!inTitle && !inText) return;
        score += (inTitle ? 10 : 0) + (inText ? 1 : 0);
      }
      if (x.text.indexOf(q.toLowerCase()) >= 0) score += 5;
      found.push({ x: x, score: score });
    });
    found.sort(function (a, b) { return b.score - a.score; });
    return found.slice(0, 12).map(function (f) { return { e: f.x.e, terms: terms }; });
  }

  function dismiss() {
    current = null;
    selected = -1;
    input.removeAttribute("aria-activedescendant");
    input.setAttribute("aria-expanded", "false");
    box.hidden = true;
    box.replaceChildren();
    status.textContent = "";
  }

  async function show(cache) {
    var q = input.value.trim();
    if (failed && q && current && status.textContent) {
      current.query = q;
      return;
    }
    dismiss();
    if (!q) return;
    var request = { query: q };
    current = request;
    if (!entries && !failed) {
      if (!loading) loading = load(cache);
      await loading;
    }
    if (current !== request || input.value.trim() !== q) return;
    if (failed) {
      status.textContent = "Search unavailable. Press Enter to retry.";
      return;
    }
    var hits = search(q);
    if (!hits.length) {
      status.textContent = "Nothing found for “" + q + "”.";
      return;
    }
    box.innerHTML = hits.map(function (h, i) {
      var e = h.e;
      return '<a role="option" id="search-result-' + i + '" tabindex="-1" href="' + escapeHtml(base + e.u) +
        '"><span class="r-title">' + mark(e.h || e.p, h.terms) +
        (e.h ? ' <span class="r-page">· ' + escapeHtml(e.p) + "</span>" : "") +
        '</span><span class="r-text">' + mark(snippet(e.t, h.terms), h.terms) + "</span></a>";
    }).join("");
    box.hidden = false;
    input.setAttribute("aria-expanded", "true");
  }

  function move(d) {
    var links = box.querySelectorAll("a");
    if (!links.length) return;
    if (selected >= 0) links[selected].removeAttribute("aria-selected");
    else if (d < 0) selected = 0;
    selected = (selected + d + links.length) % links.length;
    links[selected].setAttribute("aria-selected", "true");
    input.setAttribute("aria-activedescendant", links[selected].id);
    links[selected].scrollIntoView({ block: "nearest" });
  }

  input.addEventListener("input", function () { show("default"); });
  input.addEventListener("keydown", function (ev) {
    if (ev.key === "Escape") {
      input.value = "";
      dismiss();
      input.blur();
      return;
    }
    if (!current || current.query !== input.value.trim()) return;
    if (ev.key === "Enter" && failed && status.textContent && !ev.repeat) {
      ev.preventDefault();
      failed = false;
      show("reload");
      return;
    }
    if (box.hidden) return;
    if (ev.key === "ArrowDown") { ev.preventDefault(); move(1); }
    else if (ev.key === "ArrowUp") { ev.preventDefault(); move(-1); }
    else if (ev.key === "Enter") {
      var links = box.querySelectorAll("a");
      var a = links[selected >= 0 ? selected : 0];
      if (a) { ev.preventDefault(); window.location.href = a.href; }
    }
  });
  document.addEventListener("keydown", function (ev) {
    if (ev.key === "/" && document.activeElement !== input && !/^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement.tagName)) {
      ev.preventDefault();
      input.focus();
    }
  });
  document.addEventListener("click", function (ev) {
    if (!ev.target.closest || !ev.target.closest(".search")) dismiss();
  });
})();
