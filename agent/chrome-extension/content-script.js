(() => {
  if (globalThis.ghosthandDOMBridgeLoaded) return;
  globalThis.ghosthandDOMBridgeLoaded = true;
  const endpoint = "ghosthand.dom";
  const ids = new WeakMap();
  const elements = new Map();
  const waits = new Map();
  const encoder = new TextEncoder();
  let nextId = 0;

  function shorten(value, size = 200) {
    return String(value ?? "").replace(/\s+/g, " ").trim().slice(0, size);
  }

  function clipLargeText(value, maxChars = 60000) {
    const text = String(value ?? "");
    return text.length > maxChars ? text.slice(0, maxChars) + "\n...[truncated]" : text;
  }

  function visible(el) {
    if (!el.getClientRects().length || el.closest("[hidden],[inert],[aria-hidden='true']")) return false;
    const style = getComputedStyle(el);
    return style.visibility === "visible" && style.display !== "none" && style.opacity !== "0";
  }

  function roots() {
    const result = [document];
    for (const root of result) {
      for (const el of root.querySelectorAll("*")) {
        if (el.shadowRoot) result.push(el.shadowRoot);
      }
    }
    return result;
  }

  function xpath(el) {
    if (el.getRootNode() !== document) return null;
    const parts = [];
    for (let node = el; node; node = node.parentElement) {
      const tag = node.localName;
      let index = 1;
      for (let sibling = node.previousElementSibling; sibling; sibling = sibling.previousElementSibling) {
        if (sibling.localName === tag) index++;
      }
      parts.unshift((node.namespaceURI === "http://www.w3.org/1999/xhtml" ? tag : "*[local-name()='" + tag + "']") + "[" + index + "]");
    }
    return "/" + parts.join("/");
  }

  function identify(el) {
    let id = ids.get(el);
    if (!id) {
      id = ++nextId;
      ids.set(el, id);
      elements.set(id, new WeakRef(el));
    }
    if (el.getAttribute("data-gh-id") !== String(id)) el.setAttribute("data-gh-id", id);
    return id;
  }

  function rect(el) {
    const {x, y, width, height} = el.getBoundingClientRect();
    return {x, y, width, height};
  }

  function value(el) {
    if (el instanceof HTMLInputElement && el.type === "password") return null;
    if (el instanceof HTMLSelectElement && el.multiple) return Array.from(el.selectedOptions, option => option.value);
    return el.value ?? (el.isContentEditable ? el.innerText : null);
  }

  function label(el) {
    return el.getAttribute("aria-label") || el.innerText || Array.from(el.labels ?? [], item => item.innerText).join(" ") ||
      el.getAttribute("alt") || el.getAttribute("title") || el.textContent;
  }

  function describe(el, compact = false) {
    const id = identify(el);
    const path = xpath(el);
    const current = value(el);
    return {
      gh_id: id,
      xpath: compact && path?.length > 320 ? null : path,
      selector: '[data-gh-id="' + id + '"]',
      tag: shorten(el.localName, 40), type: shorten(el.getAttribute("type"), 40) || null, role: shorten(el.getAttribute("role"), 40) || null,
      text: shorten(label(el)), placeholder: shorten(el.getAttribute("placeholder")),
      value: Array.isArray(current) ? current.slice(0, 8).map(item => shorten(item)) : current == null ? null : shorten(current),
      checked: typeof el.checked === "boolean" ? el.checked : undefined,
      rect: rect(el)
    };
  }

  const interactive = [
    "a[href]", "button", "input:not([type=hidden])", "textarea", "select", "summary", "label", "iframe", "frame", "[onclick]",
    "[tabindex]:not([tabindex='-1'])", "[contenteditable]:not([contenteditable=false])",
    "[role=button]", "[role=link]", "[role=checkbox]", "[role=radio]", "[role=tab]", "[role=option]", "[role=menuitem]",
    "[role=textbox]", "[role=combobox]", "[role=switch]", "[role=slider]", "[role=searchbox]"
  ].join(",");

  function inspect(data) {
    if (window !== window.top && (!innerWidth || !innerHeight)) return snapshot([], false, data);
    for (const [id, ref] of elements) {
      if (!ref.deref()?.isConnected) elements.delete(id);
    }
    const limit = Math.min(400, data.max_elements ?? 150);
    const filter = String(data.filter_text ?? "").toLocaleLowerCase();
    const found = [];
    let size = 0;
    for (const root of roots()) {
      for (const el of root.querySelectorAll(interactive)) {
        if (!visible(el) || (filter && ![label(el), el.getAttribute("placeholder"), el.getAttribute("role"), value(el)]
          .some(item => shorten(item, 1000).toLocaleLowerCase().includes(filter)))) continue;
        if (found.length === limit) return snapshot(found, true, data);
        const item = describe(el, true);
        size += encoder.encode(JSON.stringify(item)).length + 1;
        if (size > 170000) return snapshot(found, true, data);
        found.push(item);
      }
    }
    return snapshot(found, false, data);
  }

  function snapshot(found, truncated, data) {
    return {
      url: location.href.slice(0, 4096), title: document.title.slice(0, 512), scroll: {x: scrollX, y: scrollY}, elements: found, truncated,
      text: data.include_text === false ? undefined : shorten(document.body?.innerText, 1500)
    };
  }

  function locate(data, onlyLinks = false) {
    if (data.gh_id != null) {
      const id = Number(data.gh_id);
      const el = elements.get(id)?.deref();
      if (el?.isConnected) return [el];
      return roots().flatMap(root => Array.from(root.querySelectorAll('[data-gh-id="' + id + '"]')));
    }
    if (data.xpath) {
      const result = document.evaluate(data.xpath, document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
      return Array.from({length: result.snapshotLength}, (_, i) => result.snapshotItem(i)).filter(item => item instanceof Element);
    }
    if (data.selector) return roots().flatMap(root => Array.from(root.querySelectorAll(data.selector)));
    if (data.text) {
      const query = shorten(data.text, 1000).toLocaleLowerCase();
      const candidates = roots().flatMap(root => Array.from(root.querySelectorAll(onlyLinks ? "a[href]" :
        interactive + ",p,li,td,th,h1,h2,h3,h4,h5,h6,span")));
      const matches = candidates.filter(el => visible(el) && shorten(label(el), 2000).toLocaleLowerCase().includes(query));
      const exact = matches.filter(el => shorten(label(el), 2000).toLocaleLowerCase() === query);
      const preferred = (exact.length ? exact : matches).filter(el => el.matches(interactive));
      return preferred.length ? preferred : (exact.length ? exact : matches);
    }
    throw new Error("需要 gh_id、xpath、selector 或 text 定位元素");
  }

  function target(data, onlyLinks = false) {
    const el = locate(data, onlyLinks)[0];
    if (!el) throw new Error("找不到目标元素");
    return el;
  }

  function read(data, getter) {
    const found = locate(data).slice(0, 400);
    if (data.all) return found.map(getter);
    if (!found.length) throw new Error("找不到目标元素");
    return getter(found[0]);
  }

  function wait(data, signal) {
    const state = data.state || "appear";
    const matches = () => {
      if (state === "complete") return document.readyState === "complete";
      const found = locate(data);
      if (state === "text_contains") return found.some(el => (el.innerText ?? el.textContent ?? "").includes(data.text_contains));
      return state === "disappear" ? found.length === 0 : found.length > 0;
    };
    return new Promise((resolve, reject) => {
      const observer = new MutationObserver(check);
      const timer = setTimeout(() => finish(new Error("等待条件超时")), data.timeout_ms ?? 10000);
      const poll = setInterval(check, 100);
      function abort() { finish(new Error("浏览器操作已取消")); }
      function finish(error) {
        observer.disconnect();
        clearTimeout(timer);
        clearInterval(poll);
        signal.removeEventListener("abort", abort);
        if (error) reject(error);
        else resolve({matched: true, state});
      }
      function check() {
        try { if (matches()) finish(); }
        catch (error) { finish(error); }
      }
      signal.addEventListener("abort", abort, {once: true});
      observer.observe(document, {attributes: true, childList: true, characterData: true, subtree: true});
      if (signal.aborted) abort();
      else check();
    });
  }

  function bringIntoView(el) {
    el.scrollIntoView({behavior: "instant", block: "center", inline: "nearest"});
  }

  function mouse(el, names) {
    const {x, y, width, height} = rect(el);
    for (const type of names) {
      el.dispatchEvent(new MouseEvent(type, {
        view: window, bubbles: type !== "mouseenter", cancelable: true, composed: true,
        clientX: x + width / 2, clientY: y + height / 2, buttons: type === "mousedown" ? 1 : 0
      }));
    }
  }

  function fill(el, data) {
    const contentEditable = el.isContentEditable;
    const host = contentEditable ? el.closest("[contenteditable]") ?? el : el;
    const proto = host instanceof HTMLInputElement ? HTMLInputElement.prototype :
      host instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : null;
    if (!proto && !contentEditable) throw new Error("目标不是可编辑元素");
    if (host.disabled || host.readOnly) throw new Error("目标字段不可编辑");
    const text = String(data.value ?? "");
    const set = value => {
      if (contentEditable) host.textContent = value;
      else Object.getOwnPropertyDescriptor(proto, "value").set.call(host, value);
    };
    const input = (kind, payload) => host.dispatchEvent(new InputEvent("input", {
      inputType: kind, data: payload, bubbles: true, composed: true
    }));
    bringIntoView(host);
    host.focus();
    const key = (type, key, code) => host.dispatchEvent(new KeyboardEvent(type, {key, code, bubbles: true, cancelable: true, composed: true}));
    const last = Array.from(text).at(-1) ?? "Unidentified";
    key("keydown", last);
    if (data.clear_first) {
      set("");
      input("deleteContentBackward", null);
    }
    set(text);
    input("insertText", text);
    host.dispatchEvent(new Event("change", {bubbles: true}));
    key("keyup", last);
    if (data.submit) {
      const unhandled = key("keydown", "Enter", "Enter");
      key("keyup", "Enter", "Enter");
      if (unhandled && host instanceof HTMLInputElement && host.form) {
        const submitter = Array.from(host.form.elements).find(control =>
          (control instanceof HTMLButtonElement || control instanceof HTMLInputElement) && control.type === "submit" && !control.disabled);
        host.form.requestSubmit(submitter);
      }
    }
    return {filled: true};
  }

  function selectElement(el) {
    if (!(el instanceof HTMLSelectElement)) throw new Error("目标不是 select 元素");
    return el;
  }

  function select(el, data) {
    selectElement(el);
    if (el.disabled) throw new Error("目标下拉框不可编辑");
    const options = Array.from(el.options);
    const values = Array.isArray(data.value) ? data.value.map(String) : [String(data.value)];
    const selected = Number.isInteger(data.index) ? [options[data.index]] :
      values.map(item => options.find(option => option.value === item) ?? options.find(option => option.text === item));
    if (!selected.length || selected.some(option => !option || option.disabled || option.closest("optgroup[disabled]"))) {
      throw new Error("找不到可选择的选项");
    }
    if (!el.multiple && selected.length > 1) throw new Error("目标下拉框只允许单选");
    if (el.multiple) {
      const setter = Object.getOwnPropertyDescriptor(HTMLOptionElement.prototype, "selected").set;
      for (const option of options) setter.call(option, selected.includes(option));
    } else {
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "selectedIndex").set.call(el, selected[0].index);
    }
    el.dispatchEvent(new Event("input", {bubbles: true, composed: true}));
    el.dispatchEvent(new Event("change", {bubbles: true}));
    return value(el);
  }

  function checkbox(el, data, write) {
    const desired = data.value === undefined ? true : Boolean(data.value);
    if (el instanceof HTMLInputElement && ["radio", "checkbox"].includes(el.type)) {
      if (write && el.checked !== desired) {
        if (el.disabled) throw new Error("目标选项不可编辑");
        if (el.type === "radio" && !desired) {
          Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "checked").set.call(el, false);
          el.dispatchEvent(new Event("input", {bubbles: true, composed: true}));
          el.dispatchEvent(new Event("change", {bubbles: true}));
        } else {
          el.click();
        }
      }
      return {checked: el.checked};
    }
    const role = el.getAttribute("role");
    if (["checkbox", "radio", "switch"].includes(role)) {
      const current = el.getAttribute("aria-checked") === "true";
      if (write && current !== desired) {
        if (el.matches(":disabled,[aria-disabled='true']")) throw new Error("目标选项不可编辑");
        clickElement(el);
      }
      return {checked: el.getAttribute("aria-checked") === "true"};
    }
    throw new Error("目标不是单选框或复选框");
  }

  function clickElement(el) {
    bringIntoView(el);
    mouse(el, ["mouseover", "mousedown", "mouseup"]);
    if (typeof el.click === "function") el.click();
    else mouse(el, ["click"]);
  }

  function doubleClickElement(el) {
    bringIntoView(el);
    const {x, y, width, height} = rect(el);
    const base = {view: window, bubbles: true, cancelable: true, composed: true, clientX: x + width / 2, clientY: y + height / 2};
    el.dispatchEvent(new MouseEvent("mouseover", base));
    for (const detail of [1, 2]) {
      el.dispatchEvent(new MouseEvent("mousedown", {...base, detail, buttons: 1}));
      el.dispatchEvent(new MouseEvent("mouseup", {...base, detail, buttons: 0}));
      el.dispatchEvent(new MouseEvent("click", {...base, detail, buttons: 0}));
    }
    el.dispatchEvent(new MouseEvent("dblclick", {...base, detail: 2, buttons: 0}));
  }

  function rightClickElement(el) {
    bringIntoView(el);
    const {x, y, width, height} = rect(el);
    const base = {view: window, bubbles: true, cancelable: true, composed: true, clientX: x + width / 2, clientY: y + height / 2, button: 2};
    el.dispatchEvent(new MouseEvent("mouseover", {...base, button: 0}));
    el.dispatchEvent(new MouseEvent("mousedown", {...base, buttons: 2}));
    el.dispatchEvent(new MouseEvent("mouseup", {...base, buttons: 0}));
    el.dispatchEvent(new MouseEvent("contextmenu", {...base, buttons: 0}));
  }

  function clearEditable(el) {
    return fill(el, {value: "", clear_first: true});
  }

  function normalizeKey(raw) {
    const k = String(raw ?? "").trim();
    const alias = {
      esc: "Escape", escape: "Escape", enter: "Enter", return: "Enter", tab: "Tab",
      space: " ", " ": " ", backspace: "Backspace", delete: "Delete", del: "Delete",
      up: "ArrowUp", arrowup: "ArrowUp", down: "ArrowDown", arrowdown: "ArrowDown",
      left: "ArrowLeft", arrowleft: "ArrowLeft", right: "ArrowRight", arrowright: "ArrowRight",
      home: "Home", end: "End", pageup: "PageUp", pagedown: "PageDown"
    };
    const key = alias[k.toLowerCase()] ?? k;
    const code = key === " " ? "Space" : key.length === 1 && /[a-z]/i.test(key) ? "Key" + key.toUpperCase() :
      key.length === 1 && /[0-9]/.test(key) ? "Digit" + key : key;
    return {key, code};
  }

  function pressKey(data) {
    const hasLocator = data.gh_id != null || data.xpath || data.selector || data.text;
    const el = hasLocator ? target(data) : (document.activeElement && document.activeElement !== document.body ? document.activeElement : document.body);
    if (!el) throw new Error("找不到目标元素");
    if (hasLocator) {
      bringIntoView(el);
      if (typeof el.focus === "function") el.focus();
    }
    const mods = new Set((Array.isArray(data.modifiers) ? data.modifiers : []).map(m => String(m).toLowerCase()));
    const {key, code} = normalizeKey(data.key);
    const init = {
      key, code, bubbles: true, cancelable: true, composed: true,
      ctrlKey: mods.has("ctrl") || mods.has("control"),
      altKey: mods.has("alt"),
      shiftKey: mods.has("shift"),
      metaKey: mods.has("meta") || mods.has("cmd")
    };
    const unhandled = el.dispatchEvent(new KeyboardEvent("keydown", init));
    if (key.length === 1 || key === "Enter") el.dispatchEvent(new KeyboardEvent("keypress", init));
    el.dispatchEvent(new KeyboardEvent("keyup", init));
    if (key === "Enter" && unhandled && el instanceof HTMLInputElement && el.form && !init.ctrlKey && !init.altKey && !init.metaKey) {
      const submitter = Array.from(el.form.elements).find(control =>
        (control instanceof HTMLButtonElement || control instanceof HTMLInputElement) && control.type === "submit" && !control.disabled);
      el.form.requestSubmit(submitter);
    }
    return {pressed: true, key};
  }

  function readScope(data) {
    if (data.xpath || data.selector) return target(data);
    return document.body || document.documentElement;
  }

  function pickMainContainer(root) {
    if (root !== document.body && root !== document.documentElement) return root;
    const preferred = root.querySelector("article, main, [role='main']");
    if (preferred && visible(preferred) && (preferred.innerText ?? "").trim().length >= 120) return preferred;
    return root;
  }

  function extractMarkdown(root) {
    const skipTags = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "SVG", "CANVAS", "IFRAME", "OBJECT", "EMBED"]);
    const chromeTags = new Set(["NAV", "ASIDE", "FOOTER", "HEADER"]);
    const lines = [];
    const blockTags = new Set(["P", "DIV", "SECTION", "ARTICLE", "MAIN", "LI", "BLOCKQUOTE", "PRE", "TR", "H1", "H2", "H3", "H4", "H5", "H6", "HR", "DT", "DD"]);
    function walk(node, inMain) {
      if (!node) return;
      if (node.nodeType === Node.TEXT_NODE) {
        const text = node.textContent.replace(/\s+/g, " ");
        if (text.trim()) lines.push(text);
        return;
      }
      if (node.nodeType !== Node.ELEMENT_NODE) return;
      const tag = node.tagName;
      if (skipTags.has(tag)) return;
      if (!inMain && chromeTags.has(tag) && node !== root) return;
      if (node.matches("[hidden],[inert],[aria-hidden='true']")) return;
      const style = getComputedStyle(node);
      if (style.display === "none" || style.visibility === "hidden") return;
      if (tag === "BR") { lines.push("\n"); return; }
      if (tag === "HR") { lines.push("\n---\n"); return; }
      if (/^H[1-6]$/.test(tag)) {
        const text = shorten(node.innerText ?? node.textContent, 500);
        if (text) lines.push("\n" + "#".repeat(Number(tag[1])) + " " + text + "\n");
        return;
      }
      if (tag === "PRE") {
        const code = String(node.innerText ?? node.textContent ?? "").trim();
        if (code) lines.push("\n```\n" + code.slice(0, 12000) + "\n```\n");
        return;
      }
      if (tag === "TR") {
        const cells = Array.from(node.children).filter(c => c.tagName === "TD" || c.tagName === "TH")
          .map(c => shorten(c.innerText ?? c.textContent, 300));
        if (cells.some(Boolean)) lines.push("\n| " + cells.join(" | ") + " |\n");
        return;
      }
      if (tag === "LI") {
        const text = shorten(node.innerText ?? node.textContent, 1000);
        if (text) lines.push("\n- " + text + "\n");
        return;
      }
      if (tag === "BLOCKQUOTE") {
        const text = shorten(node.innerText ?? node.textContent, 2000);
        if (text) lines.push("\n> " + text + "\n");
        return;
      }
      const nextMain = inMain || tag === "MAIN" || tag === "ARTICLE";
      const isBlock = blockTags.has(tag);
      if (isBlock) lines.push("\n");
      for (const child of node.childNodes) walk(child, nextMain);
      if (isBlock) lines.push("\n");
    }
    walk(root, root.matches?.("article, main, [role='main']") ?? false);
    return lines.join("").replace(/[ \t]+\n/g, "\n").replace(/\n{3,}/g, "\n\n").trim();
  }

  function readPage(data) {
    const mode = data.mode || "article";
    const scope = readScope(data);
    if (!scope) throw new Error("页面文档尚未就绪");
    const filter = String(data.filter_text ?? "").trim().toLocaleLowerCase();
    const maxItems = Math.min(300, Math.max(1, Number(data.max_items ?? 100)));
    const base = {mode, url: location.href.slice(0, 4096), title: document.title.slice(0, 512)};

    if (mode === "meta") {
      const meta = name => document.querySelector(`meta[name="${name}"], meta[property="${name}"]`)?.getAttribute("content")?.slice(0, 1000) ?? "";
      return {
        ...base,
        lang: document.documentElement?.lang ?? "",
        description: meta("description"),
        canonical: document.querySelector("link[rel='canonical']")?.getAttribute("href")?.slice(0, 2048) ?? "",
        og_title: meta("og:title"),
        og_description: meta("og:description"),
        selection: String(window.getSelection?.()?.toString() ?? "").trim().slice(0, 4000)
      };
    }
    if (mode === "headings") {
      const headings = [];
      for (const el of scope.querySelectorAll("h1,h2,h3,h4,h5,h6")) {
        if (!visible(el)) continue;
        const text = shorten(el.innerText ?? el.textContent, 300);
        if (!text || (filter && !text.toLocaleLowerCase().includes(filter))) continue;
        headings.push({level: Number(el.tagName[1]), text});
        if (headings.length >= maxItems) break;
      }
      return {...base, headings};
    }
    if (mode === "links") {
      const links = [];
      const seen = new Set();
      let total = 0;
      for (const el of scope.querySelectorAll("a[href]")) {
        if (!visible(el)) continue;
        const href = el.href?.slice(0, 2048) ?? "";
        const text = shorten(label(el), 300);
        if (!href || /^(javascript:|mailto:)/i.test(href) && !text) continue;
        if (filter && !text.toLocaleLowerCase().includes(filter) && !href.toLocaleLowerCase().includes(filter)) continue;
        const key = href + "\0" + text;
        if (seen.has(key)) continue;
        seen.add(key);
        total++;
        if (links.length < maxItems) {
          links.push({text, href, title: shorten(el.getAttribute("title"), 200) || undefined});
        }
      }
      return {...base, total, truncated: total > links.length, links};
    }
    if (mode === "tables") {
      const tables = [];
      let total = 0;
      for (const table of scope.querySelectorAll("table")) {
        if (!visible(table)) continue;
        const caption = shorten(table.caption?.innerText, 200);
        const rows = Array.from(table.querySelectorAll("tr")).map(tr =>
          Array.from(tr.children).filter(c => c.tagName === "TH" || c.tagName === "TD")
            .map(c => shorten(c.innerText ?? c.textContent, 300))
        ).filter(row => row.some(Boolean));
        if (!rows.length) continue;
        if (filter && !caption.toLocaleLowerCase().includes(filter) &&
          !rows.some(r => r.some(c => c.toLocaleLowerCase().includes(filter)))) continue;
        total++;
        if (tables.length < Math.min(maxItems, 20)) {
          const hasTh = table.querySelector("thead th, tr:first-child th") != null;
          const headers = hasTh ? rows[0] : [];
          const body = (hasTh ? rows.slice(1) : rows).slice(0, 100);
          tables.push({caption: caption || undefined, headers, rows: body, truncated_rows: rows.length - (hasTh ? 1 : 0) > body.length});
        }
      }
      return {...base, total, truncated: total > tables.length, tables};
    }

    // Default: "article" mode
    const container = pickMainContainer(scope);
    let full = extractMarkdown(container);
    if (full.length < 80 && container !== scope) full = extractMarkdown(scope);
    if (!full) full = String(scope.innerText ?? "").trim();
    const offset = Math.max(0, Number(data.offset ?? 0));
    const maxChars = Math.min(40000, Math.max(200, Number(data.max_chars ?? 16000)));
    const slice = full.slice(offset, offset + maxChars);
    const hasMore = offset + slice.length < full.length;
    return {
      ...base,
      content: slice,
      offset,
      returned_chars: slice.length,
      total_chars: full.length,
      has_more: hasMore,
      next_offset: hasMore ? offset + slice.length : undefined
    };
  }

  function similar(el) {
    let branch = el;
    const path = [];
    const listItem = el.closest("tr,li,[role=row],[role=listitem]");
    let withinItem = listItem && listItem !== el;
    while (branch.parentElement && branch.parentElement !== document.body) {
      const matches = Array.from(branch.parentElement.children).filter(node => node.localName === branch.localName);
      if (!withinItem && matches.length > 1) {
        return matches.slice(0, 80).map(node => path.reduceRight((parent, step) =>
          parent && Array.from(parent.children).filter(child => child.localName === step.tag)[step.index], node))
          .filter(Boolean).map(node => describe(node, true));
      }
      path.push({tag: branch.localName, index: matches.indexOf(branch)});
      branch = branch.parentElement;
      if (branch === listItem) withinItem = false;
    }
    return [describe(el, true)];
  }

  async function screenshot(el) {
    bringIntoView(el);
    if (!globalThis.html2canvas) throw new Error("元素截图库未加载");
    const {width, height} = rect(el);
    if (!width || !height) throw new Error("元素没有可截图区域");
    const scale = Math.min(devicePixelRatio, 2000 / Math.max(width, height), Math.sqrt(1600000 / (width * height)));
    const canvas = await html2canvas(el, {scale, logging: false, useCORS: true, backgroundColor: "#fff",
      ignoreElements: node => node instanceof HTMLInputElement && node.type === "password"});
    return {jpeg: canvas.toDataURL("image/jpeg", 0.82)};
  }

  const actions = {
    "Chrome.InspectDOM": inspect,
    "Chrome.ReadPage": readPage,
    "Chrome.GetTitle": () => document.title,
    "Chrome.GetUrl": () => location.href,
    "Chrome.GetViewSource": () => clipLargeText(document.documentElement?.outerHTML ?? ""),
    "Chrome.Exists": data => locate(data).length > 0,
    "Chrome.Wait": wait,
    "Chrome.GetText": data => read(data, el => clipLargeText(el.innerText ?? el.textContent, data.all ? 4000 : 60000)),
    "Chrome.GetValue": data => read(data, value),
    "Chrome.GetinnerHTML": data => read(data, el => clipLargeText(el.outerHTML, data.all ? 4000 : 60000)),
    "Chrome.GetAttributes": data => read(data, el => Object.fromEntries(
      (data.attributes ?? (data.attribute ? [data.attribute] : el.getAttributeNames())).map(name => [name, el.getAttribute(name)]))),
    "Chrome.GetRectangleByXpath": data => read(data, rect),
    "Chrome.GetParentElement": data => target(data).parentElement ? describe(target(data).parentElement) : null,
    "Chrome.GetChildElement": data => Array.from(target(data).children).slice(0, 80).map(el => describe(el, true)),
    "Chrome.GetSiblingElement": data => {
      const el = target(data);
      return Array.from(el.parentElement?.children ?? []).filter(node => node !== el).slice(0, 80).map(node => describe(node, true));
    },
    "Chrome.GetSimilar": data => similar(target(data)),
    "Chrome.Click": data => {
      const el = target(data);
      if (el.matches(":disabled")) throw new Error("目标元素已禁用");
      clickElement(el);
      return {clicked: true};
    },
    "Chrome.DoubleClick": data => {
      const el = target(data);
      if (el.matches(":disabled")) throw new Error("目标元素已禁用");
      doubleClickElement(el);
      return {double_clicked: true};
    },
    "Chrome.RightClick": data => {
      const el = target(data);
      if (el.matches(":disabled")) throw new Error("目标元素已禁用");
      rightClickElement(el);
      return {right_clicked: true};
    },
    "Chrome.ClickByLinkText": data => {
      const el = target(data, true);
      if (!el.matches("a[href]")) throw new Error("目标不是链接");
      clickElement(el);
      return {clicked: true};
    },
    "Chrome.SetValue": data => fill(target(data), data),
    "Chrome.Clear": data => clearEditable(target(data)),
    "Chrome.PressKey": pressKey,
    "Chrome.GetSelect": data => read(data, el => value(selectElement(el))),
    "Chrome.SetSelect": data => select(target(data), data),
    "Chrome.GetSelectOptions": data => Array.from(selectElement(target(data)).options, option =>
      ({value: option.value, text: option.text, selected: option.selected, disabled: option.disabled})),
    "Chrome.setRadioCheckBox": data => checkbox(target(data), data, true),
    "Chrome.getRadioCheckBoxStatus": data => checkbox(target(data), data, false),
    "Chrome.ScrollToView": data => { bringIntoView(target(data)); return {x: scrollX, y: scrollY}; },
    "Chrome.ScrollPage": data => {
      const distance = data.distance ?? (data.pages ?? 1) * (["left", "right"].includes(data.direction) ? innerWidth : innerHeight);
      const direction = data.direction ?? "down";
      scrollBy({left: direction === "left" ? -distance : direction === "right" ? distance : 0,
        top: direction === "up" ? -distance : direction === "down" ? distance : 0, behavior: "instant"});
      return {x: scrollX, y: scrollY};
    },
    "Chrome.Focus": data => { target(data).focus(); return {focused: true}; },
    "Chrome.Hover": data => {
      const el = target(data);
      bringIntoView(el);
      mouse(el, ["mouseover", "mouseenter", "mousemove"]);
      return {hovered: true};
    },
    "Chrome.ScreenShotToBase64": data => screenshot(target(data)),
    "Chrome.SwitchToFrame": data => {
      const frame = target(data);
      if (!frame.matches("iframe,frame") || !frame.contentWindow) throw new Error("目标不是可访问的 iframe");
      frame.contentWindow.postMessage({ghosthandFrameProbe: data.probe}, "*");
      return true;
    }
  };

  if (window !== window.top) {
    window.addEventListener("message", event => {
      if (event.source !== window.parent || typeof event.data?.ghosthandFrameProbe !== "string") return;
      chrome.runtime.sendMessage({ghosthandFrameProbe: event.data.ghosthandFrameProbe}).catch(() => {});
    });
  }

  chrome.runtime.onMessage.addListener((message, sender, reply) => {
    if (sender.id !== chrome.runtime.id || message?.endpoint !== endpoint) return false;
    if (message.code === "Browser.cancel") {
      waits.get(message.operation)?.abort();
      return false;
    }
    const action = Object.hasOwn(actions, message.code) ? actions[message.code] : null;
    if (!action) return false;
    const controller = new AbortController();
    if (message.code === "Chrome.Wait") waits.set(message.operation, controller);
    Promise.resolve().then(() => action(message.data ?? {}, controller.signal))
      .then(data => reply({ok: true, data}), error => reply({ok: false, error: error.message || String(error)}))
      .finally(() => waits.delete(message.operation));
    return true;
  });
})();
