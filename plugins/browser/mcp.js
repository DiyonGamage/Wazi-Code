// The browser's tools on the app's client MCP server (`browser_*`): the agent lists, opens,
// navigates, shows and closes the session's pages, reads a page's accessibility tree with `@eN`
// references, highlights one, runs JavaScript, takes a screenshot and sends raw DevTools
// commands. Each answers for the session whose agent called it.

const mcp = {};

const MAX_TEXT_BYTES = 32 * 1024;
const UNSUPPORTED = "The browser isn't available on this platform yet in OpenCode (Rune)";

const ACTIONABLE = new Set([
    "button",
    "link",
    "textbox",
    "searchbox",
    "combobox",
    "checkbox",
    "radio",
    "option",
]);

function truncate(s) {
    let bytes = 0;
    let cutIndex = 0;
    let cutBytes = 0;
    let truncated = false;
    let i = 0;
    while (i < s.length) {
        const cp = s.codePointAt(i);
        const step = cp > 0xffff ? 2 : 1;
        const cpBytes = cp <= 0x7f ? 1 : cp <= 0x7ff ? 2 : cp <= 0xffff ? 3 : 4;
        if (!truncated) {
            if (bytes + cpBytes <= MAX_TEXT_BYTES) {
                cutIndex = i + step;
                cutBytes = bytes + cpBytes;
            } else {
                truncated = true;
            }
        }
        bytes += cpBytes;
        i += step;
    }
    if (!truncated) {
        return s;
    }
    return `${s.slice(0, cutIndex)}… [truncated ${bytes - cutBytes} bytes]`;
}

const QUOTE_MAP = {
    "\\": "\\\\",
    '"': '\\"',
    "\n": "\\n",
    "\r": "\\r",
    "\t": "\\t",
};

// A name as Rust's `{:?}` quotes it.
function quote(s) {
    const escaped = s.replace(/[\\"\n\r\t]/g, (ch) => QUOTE_MAP[ch]);
    return `"${escaped}"`;
}

function compact(v) {
    if (typeof v === "string") {
        return truncate(v);
    }
    return v;
}

mcp.create = function (ctx, Browser, Layout) {
    // Each page's `@eN` references from its last snapshot, and the next number to hand out.
    const refs = new Map();
    const navigating = new Set();
    const lastVisit = new Map();
    const blocked = new Map();
    const warning = "Traffic verification required. Stop automated requests and ask the user to inspect the browser.";
    function guard(tab, content, sid) {
        const challenge = /unusual traffic|verify you are human|too many requests|unusual activity|are you a robot/i;
        if (challenge.test(tab.Title()) || /google[.][^/]+\/sorry\//i.test(tab.Url()) || challenge.test(content.slice(0,600))) {
            blocked.set(sid, Date.now()+60000);
            refs.delete(tab.Id);
            tab.Show({sessionId:sid,background:false});
            throw new Error(warning);
        }
    }

    let nextRef = 1;

    function id(tab) {
        const n = Number(tab.Id);
        return Number.isFinite(n) ? n : 0;
    }

    function page(tab) {
        return { tabID: id(tab), url: tab.Url(), title: tab.Title() };
    }

    function lookup(wanted, sid) {
        for (const candidate of Browser.Tabs(sid)) {
            if (id(candidate) === Number(wanted)) {
                return candidate;
            }
        }
        return null;
    }

    // The page `args.tabID` names, else the session's: a missing one raises the tool's error.
    function target(args, sid) {
        const wanted = args.tabID;
        const tab = wanted != null ? lookup(wanted, sid) : Browser.Active(sid);
        if (tab == null) {
            throw new Error(wanted != null ? `No browser tab with tabID ${wanted}` : "No open browser tab");
        }
        return tab;
    }

    // Sessions whose agent used these tools: such a session's next turn may well open a page again,
    // so the engine starts as the turn begins when none of its pages is open (every turn would
    // start it for the many that never open one).
    const used = new Set();
    let watchingSessions = false;
    function ensureSessionWatch() {
        if (watchingSessions) {
            return;
        }
        // Listen for `session.execution.started` across all servers instead of `Sessions.Changed`
        // so browser MCP sessions never subscribe to per-delta session sweeps. Re-firing on
        // steer/compaction is harmless because `Browser.Prepare(30)` is idempotent.
        ctx.GetService("Server").OnEvent("session.execution.started", { server: "*" }).Connect((event) => {
            const sid = event && event.data && typeof event.data === "object" ? event.data.sessionID : null;
            if (typeof sid === "string" && used.has(sid) && Browser.Tabs(sid).length === 0) {
                Browser.Prepare(30);
            }
        });
        watchingSessions = true;
    }

    async function navigate(fn, args, sid) {
        try {
            const result = await fn(args, sid);
            const tab = lookup(result.tabID, sid);
            if (tab) guard(tab, "", sid);
            return result;
        } finally {
            navigating.delete(sid);
        }
    }

    function checkEngine() {
        if (!Browser.Available()) {
            throw new Error(UNSUPPORTED);
        }
        const eng = Browser.Engine();
        if (eng.state === "unsupported") {
            throw new Error(UNSUPPORTED);
        }
        if (eng.state === "failed") {
            throw new Error(eng.message || "Browser engine failed to start");
        }
    }

    async function waitEngine(created) {
        const startedAt = Date.now();
        let startingSince = null;
        while (true) {
            const st = Browser.Engine().state;
            if (st === "downloading" || st === "verifying") {
                startingSince = null;
                if (Date.now() - startedAt >= 300000) {
                    break;
                }
                await task.wait(0.2);
                continue;
            }
            if (st === "starting") {
                const now = Date.now();
                if (startingSince == null) {
                    startingSince = now;
                }
                if (now - startingSince >= 30000 || now - startedAt >= 300000) {
                    break;
                }
                await task.wait(0.05);
                continue;
            }
            break;
        }
        const eng = Browser.Engine();
        if (eng.state === "ready") {
            return;
        }
        if (eng.state === "downloading" || eng.state === "verifying") {
            throw new Error("Browser engine is still downloading; try again in a moment");
        }
        if (created != null) {
            created.Close();
        }
        if (eng.state === "unsupported") {
            throw new Error(UNSUPPORTED);
        }
        if (eng.state === "failed") {
            throw new Error(eng.message || "Browser engine failed to start");
        }
        if (eng.state === "starting") {
            throw new Error("Browser engine is still starting; try again in a moment");
        }
        throw new Error("Browser engine isn't installed yet in OpenCode (Rune)");
    }

    // Answer once the page says where it went (it changed address and stopped loading, was refused
    // after `beforeRejected`, or failed), as Desktop's navigate answers after the load; at most 10 s.
    // When `idleGraceTicks` is set (reusing a tab already at the target URL), exit after that
    // grace if loading never flips true (e.g. instant local/mock/same-document navigation).
    async function waitLoad(tab, before, beforeRejected, idleGraceTicks = null) {
        let loaded = tab.Loading();
        for (let i = 0; i < 100; i++) {
            const st = Browser.Engine().state;
            if (st === "failed" || st === "unsupported") {
                break;
            }
            if (tab.Rejected() > beforeRejected || tab.LoadError() != null || ((loaded || tab.Url() !== before) && !tab.Loading())) {
                break;
            }
            if (idleGraceTicks != null && !loaded && i >= idleGraceTicks) {
                break;
            }
            await task.wait(0.1);
            loaded = loaded || tab.Loading();
        }
    }

    function refusalMessage(code) {
        if (code === "browser.address.credentials") {
            return "URLs with a user name or password are not supported. Remove them from the URL.";
        }
        if (code === "browser.address.home") {
            return "Local file previews are disabled when the session folder is your home directory. Open a project folder instead.";
        }
        if (code === "browser.address.broad_workspace") {
            return "Local file previews are disabled because this session's folder is too broad. Open a project folder instead.";
        }
        if (code === "browser.address.workspace") {
            return "Only HTTP, HTTPS, about:blank, and file URLs inside the workspace are supported.";
        }
        if (code === "browser.preview.restricted") {
            return "This preview tried to load files it is not allowed to read.";
        }
        if (code === "browser.preview.unsupported") {
            return "This preview requires an updated browser engine.";
        }
        if (code === "browser.controlled.inherited_permission") {
            return "Controlled browser actions are blocked on this site because it holds a profile permission.";
        }
        if (code === "browser.passkeys.unrestricted") {
            return "This tab's page was stopped: passkeys could not be turned off for it, which a tab the agent drives requires.";
        }
        return "Only HTTP, HTTPS, and about:blank URLs are supported.";
    }

    function normalizeUrl(raw, sid) {
        try {
            return Browser.NormalizeUrl(raw, sid);
        } catch (err) {
            let msg = String(err && err.message !== undefined ? err.message : err).replace(/^runtime error: /, "");
            const firstLine = /^([^\r\n]+)/.exec(msg);
            throw new Error(firstLine ? firstLine[1] : msg);
        }
    }

    const handlers = {};

    function handle(name, call) {
        handlers[name] = call;
    }

    handle("browser_tabs", (_, sid) => {
        const tabs = [];
        for (const tab of Browser.Tabs(sid)) {
            tabs.push({
                tabID: id(tab),
                url: tab.Url(),
                title: tab.Title(),
                loading: tab.Loading(),
                canGoBack: tab.CanGoBack(),
                canGoForward: tab.CanGoForward(),
            });
        }
        const focused = Browser.Active(sid);
        return { open: Layout.RegionOpen(sid), focusedTabID: focused ? id(focused) : null, tabs };
    });

    handle("browser_open", async (args, sid) => {
        checkEngine();
        const normalized = normalizeUrl(typeof args.url === "string" ? args.url : "about:blank", sid);
        if (typeof Browser.OpenOrReuseAgentTabAsync === "function") {
            const opened = await Browser.OpenOrReuseAgentTabAsync({ url: normalized, sessionId: sid, background: true });
            if (opened == null) {
                throw new Error(UNSUPPORTED);
            }
            const { tab, reused, beforeUrl, beforeRejected } = opened;
            if (reused) {
                await waitEngine(null);
                await waitLoad(tab, beforeUrl, beforeRejected, 12);
                if (tab.Rejected() > beforeRejected) {
                    throw new Error(refusalMessage(tab.Refusal() || "browser.address.web"));
                }
                return { tabID: id(tab), url: tab.Url() };
            }
            await waitEngine(tab);
            if (normalized !== "about:blank") {
                await waitLoad(tab, "", 0);
            }
            if (tab.Rejected() > 0) {
                const refused = tab.Refusal() || "browser.address.web";
                tab.Close();
                throw new Error(refusalMessage(refused));
            }
            return { tabID: id(tab), url: tab.Url() };
        }
        const tab = await Browser.OpenAsync({ url: normalized, sessionId: sid, background: true });
        if (tab == null) {
            throw new Error(UNSUPPORTED);
        }
        await waitEngine(tab);
        if (normalized !== "about:blank") {
            await waitLoad(tab, "", 0);
        }
        if (tab.Rejected() > 0) {
            const refused = tab.Refusal() || "browser.address.web";
            tab.Close();
            throw new Error(refusalMessage(refused));
        }
        return { tabID: id(tab), url: tab.Url() };
    });

    handle("browser_navigate", async (args, sid) => {
        const url = typeof args.url === "string" ? args.url : "";
        if (/^\s*$/.test(url)) {
            throw new Error("Missing 'url'");
        }
        checkEngine();
        if (args.tabID != null && lookup(args.tabID, sid) == null) {
            throw new Error(`No browser tab with tabID ${args.tabID}`);
        }
        const normalized = normalizeUrl(url, sid);
        const tab = args.tabID != null ? lookup(args.tabID, sid) : Browser.Active(sid);
        if (tab == null) {
            const opened = await Browser.OpenAsync({ url: normalized, sessionId: sid, background: true });
            if (opened == null) {
                throw new Error(UNSUPPORTED);
            }
            await waitEngine(opened);
            if (normalized !== "about:blank") {
                await waitLoad(opened, "", 0);
            }
            if (opened.Rejected() > 0) {
                const refused = opened.Refusal() || "browser.address.web";
                opened.Close();
                throw new Error(refusalMessage(refused));
            }
            return { tabID: id(opened), url: opened.Url() };
        }
        const before = tab.Url();
        const beforeRejected = tab.Rejected();
        tab.Navigate(normalized);
        tab.Show({ sessionId: sid, background: true });
        await task.wait(0.05);
        await waitEngine(null);
        await waitLoad(tab, before, beforeRejected);
        if (tab.Rejected() > beforeRejected) {
            throw new Error(refusalMessage(tab.Refusal() || "browser.address.web"));
        }
        return { tabID: id(tab), url: tab.Url() };
    });

    handle("browser_focus", (args, sid) => {
        if (args.tabID == null) {
            throw new Error("Missing 'tabID'");
        }
        const tab = lookup(args.tabID, sid);
        if (tab == null) {
            throw new Error(`No browser tab with tabID ${args.tabID}`);
        }
        tab.Show({ sessionId: sid, background: true });
        return page(tab);
    });

    handle("browser_close", (args, sid) => {
        const tab = target(args, sid);
        refs.delete(tab.Id);
        tab.Close();
        return { closedTabID: id(tab) };
    });

    handle("browser_snapshot", async (args, sid) => {
        const tab = target(args, sid);
        const depth = Math.max(1, Math.min(32, typeof args.depth === "number" ? Math.floor(args.depth) : 8));
        const tree = await tab.DevtoolsAsync("Accessibility.getFullAXTree", { depth });
        const mine = new Map();
        if (refs.size >= 32) refs.clear();
        refs.set(tab.Id, mine);
        const source = tab.Url();
        const lines = [];
        const nodes = typeof tree === "object" && tree !== null && Array.isArray(tree.nodes) ? tree.nodes : [];
        const limit = Math.min(nodes.length, 300);
        for (let n = 0; n < limit; n++) {
            const node = nodes[n];
            if (node.ignored !== true) {
                const role = typeof node.role === "object" && node.role !== null && typeof node.role.value === "string" ? node.role.value : "node";
                const name = typeof node.name === "object" && node.name !== null && typeof node.name.value === "string" ? node.name.value.trim() : "";
                const actionable = ACTIONABLE.has(role);
                let prefix = "";
                if (actionable && typeof node.backendDOMNodeId === "number") {
                    const ref = `@e${nextRef}`;
                    nextRef += 1;
                    mine.set(ref, { backendDOMNodeId: node.backendDOMNodeId, name, role, source, depth });
                    prefix = `${ref} `;
                }
                if (actionable || name !== "") {
                    lines.push(`${prefix}[${role}] ${quote(name)}`);
                }
            }
        }
        const out = page(tab);
        out.snapshot = truncate(lines.join("\n"));
        guard(tab, out.snapshot, sid);
        return out;
    });

    handle("browser_read", async (args, sid) => {
        const tab = target(args, sid);
        const offset = Number.isInteger(args.offset) && args.offset >= 0 ? args.offset : 0;
        const source = tab.Url();
        const answer = await tab.DevtoolsAsync("Runtime.evaluate", {
            expression: `(() => {
                const main = document.querySelector("main,article,[role=main]") || document.body;
                if (!main) return null;
                const t = main.innerText || "";
                const i = ${offset};
                const links = [];
                for (const a of main.querySelectorAll("a[href]")) {
                    if (links.length >= 18) break;
                    if (!/^https?:$/.test(a.protocol) || !a.innerText.trim() || !a.getClientRects().length) continue;
                    links.push({ label: a.innerText.trim().slice(0,100), url: a.href.slice(0,500) });
                }
                return { text:t.slice(i,i+6000), nextOffset:i+6000<t.length ? i+6000 : null, links };
            })()`,
            returnByValue: true,
        });
        if (tab.Url() !== source || !answer.result || !answer.result.value) {
            throw new Error("Page unavailable or changed. Retry when loaded.");
        }
        guard(tab, String(answer.result.value.text || ""), sid);
        return { tabID: id(tab), url: source, title: tab.Title(), content: answer.result.value };
    });

    handle("browser_act", async (args, sid) => {
        const tab = target(args, sid);
        const mine = refs.get(tab.Id);
        const item = mine && mine.get(args.ref);
        if (!item || item.source !== tab.Url() || tab.Loading()) {
            throw new Error("Page or ref changed. Run browser_snapshot again.");
        }
        const fill = args.action === "fill";
        if ((!fill && args.action !== "click") || (fill && (typeof args.text !== "string" || args.text.length > 4096))) {
            throw new Error("Use click or fill with up to 4096 characters.");
        }
        refs.delete(tab.Id);
        tab.Show({ sessionId: sid, background: false });
        const backendDOMNodeId = item.backendDOMNodeId;
        const current = await tab.DevtoolsAsync("Accessibility.getFullAXTree", { depth: item.depth });
        const node = current.nodes && current.nodes.find((entry) => entry.backendDOMNodeId === backendDOMNodeId && !entry.ignored);
        if (!node || node.ignored || !node.role || node.role.value !== item.role ||
            (node.name ? String(node.name.value).trim() : "") !== item.name || item.source !== tab.Url()) {
            throw new Error("Control changed. Inspect the page again.");
        }
        const resolved = await tab.DevtoolsAsync("DOM.resolveNode", { backendNodeId: backendDOMNodeId });
        const objectId = resolved.object && resolved.object.objectId;
        if (!objectId) throw new Error("Control no longer available.");
        try {
            const answer = await tab.DevtoolsAsync("Runtime.callFunctionOn", {
                objectId,
                functionDeclaration: `function(fill, text, source) {
                    if (!this.isConnected || location.href !== source || this.matches(":disabled,[aria-disabled=true],input[type=file],input[type=password]") ||
                        !this.getClientRects().length || this.closest("[inert]")) return false;
                    this.scrollIntoView({block:"center",behavior:"instant"});
                    const r = this.getBoundingClientRect();
                    const hit = this.getRootNode().elementFromPoint(r.x+r.width/2,r.y+r.height/2);
                    if (!hit || !this.contains(hit)) return false;
                    if (!fill) {
                        if (typeof this.click !== "function") return false;
                        this.click();
                        return true;
                    }
                    if (this.readOnly || !this.matches("textarea,input") ||
                        !["text","search","email","url","tel","textarea"].includes(this.type) ||
                        /password|one-time-code|cc-/.test(this.autocomplete || "")) return false;
                    this.focus();
                    const proto = this.tagName === "INPUT" ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype;
                    Object.getOwnPropertyDescriptor(proto,"value").set.call(this,text);
                    this.dispatchEvent(new Event("input",{bubbles:true}));
                    this.dispatchEvent(new Event("change",{bubbles:true}));
                    return this.value === text;
                }`,
                arguments: [{ value: fill }, { value: fill ? args.text : "" }, { value: item.source }],
                returnByValue: true,
            });
            if (!answer.result || answer.result.value !== true) {
                throw new Error("Control unavailable or unsupported. Check the page before retrying.");
            }
        } finally {
            try {
                await tab.DevtoolsAsync("Runtime.releaseObject", { objectId });
            } catch (_) {
                // A navigation already discarded this document.
            }
        }
        return { tabID: id(tab), action: args.action, dispatched: true, url: tab.Url() };
    });

    handle("browser_highlight", (args, sid) => {
        const tab = target(args, sid);
        const raw = typeof args.ref === "string" ? args.ref.trim() : "";
        if (raw === "") {
            tab.Highlight(null);
            return { tabID: id(tab) };
        }
        const key = `@${raw.replace(/^@+/, "")}`;
        const tabRefs = refs.get(tab.Id);
        const item = tabRefs ? tabRefs.get(key) : undefined;
        const node = item && item.source === tab.Url() ? item.backendDOMNodeId : null;
        if (node == null) {
            throw new Error(`Unknown ref '${key}' for tab ${id(tab)}; run browser_snapshot first`);
        }
        tab.Highlight(node);
        return { tabID: id(tab), ref: key, backendNodeId: node };
    });

    handle("browser_evaluate", async (args, sid) => {
        if (typeof args.expression !== "string") {
            throw new Error("Missing 'expression'");
        }
        const tab = target(args, sid);
        const answer = await tab.DevtoolsAsync("Runtime.evaluate", { expression: args.expression, returnByValue: true, awaitPromise: true });
        if (typeof answer !== "object" || answer === null) {
            return { tabID: id(tab) };
        }
        const exc = answer.exceptionDetails;
        if (typeof exc === "object" && exc !== null) {
            const detail =
                typeof exc.exception === "object" && exc.exception !== null && typeof exc.exception.description === "string"
                    ? exc.exception.description
                    : typeof exc.text === "string" ? exc.text
                    : "Evaluation failed";
            throw new Error(detail);
        }
        const result = typeof answer.result === "object" && answer.result !== null ? answer.result : {};
        let value;
        if (result.value != null) {
            value = compact(result.value);
        } else if (typeof result.description === "string") {
            value = truncate(result.description);
        } else {
            value = result;
        }
        return { tabID: id(tab), value };
    });

    handle("browser_screenshot", async (args, sid) => {
        const format = args.format === "jpeg" || args.format === "jpg" ? "jpeg" : args.format === "webp" ? "webp" : "png";
        const tab = target(args, sid);
        const shot = await tab.DevtoolsAsync("Page.captureScreenshot", { format });
        const data = typeof shot === "object" && shot !== null && typeof shot.data === "string" ? shot.data : "";
        if (data === "") {
            throw new Error("Screenshot returned no image data");
        }
        const meta = page(tab);
        return {
            text: `{"tabID":${id(tab)},"url":${quote(meta.url)},"title":${quote(meta.title)},"format":"${format}"}`,
            image: data,
            mimeType: `image/${format}`,
        };
    });

    handle("browser_files", (args, sid) => {
        const tab = target(args, sid);
        return { tabID: id(tab), files: tab.Files() };
    });

    handle("browser_file", async (args, sid) => {
        const tab = target(args, sid);
        const file = await tab.ReadFileAsync(String(args.fileID));
        if (file.text != null) {
            return { text: truncate(file.text) };
        }
        return { name: file.name, mime: file.mime, bytes: file.bytes, base64: file.base64 };
    });

    handle("browser_cdp", async (args, sid) => {
        const method = typeof args.method === "string" ? args.method : "";
        if (/^\s*$/.test(method)) {
            throw new Error("Missing 'method'");
        }
        const tab = target(args, sid);
        if (!Browser.Engine().policy) {
            throw new Error("browser_cdp requires an updated browser engine that enforces URL policy.");
        }
        const params = typeof args.params === "object" && args.params !== null ? args.params : {};
        const sessionId = typeof args.sessionId === "string" ? args.sessionId : undefined;
        const result = await tab.DevtoolsAsync(method, params, sessionId);
        // An answer that is one long `data` string is an image (a screenshot through CDP).
        if (typeof result === "object" && result !== null && typeof result.data === "string" && result.data.length > 256) {
            const keys = Object.keys(result);
            if (keys.length === 1 && keys[0] === "data") {
                const meta = page(tab);
                return {
                    text: `{"tabID":${id(tab)},"url":${quote(meta.url)},"title":${quote(meta.title)}}`,
                    image: result.data,
                    mimeType: "image/png",
                };
            }
        }
        return { tabID: id(tab), result: compact(result) };
    });

    return {
        call(name, args, context) {
            const fn = handlers[name];
            if (typeof fn !== "function") {
                throw new Error(`Unknown browser tool '${name}'`);
            }
            used.add(context.sessionId);
            ensureSessionWatch();
            const sid = context.sessionId;
            const now = Date.now();
            if ((blocked.get(sid) || 0) > now && name !== "browser_tabs" && name !== "browser_close" && name !== "browser_focus") {
                throw new Error(warning);
            }
            if (name === "browser_open" || name === "browser_navigate") {
                if (navigating.has(sid) || now - (lastVisit.get(sid) || 0) < 1500) {
                    throw new Error("Navigation is busy. Inspect the existing tab before retrying.");
                }
                navigating.add(sid);
                lastVisit.set(sid, now);
                return navigate(fn, args, sid);
            }
            return fn(args, sid);
        },
    };
};

module.exports = mcp;
