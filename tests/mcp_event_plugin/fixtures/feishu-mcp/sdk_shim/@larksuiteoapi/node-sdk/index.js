"use strict";

// Offline loopback test shim for `@larksuiteoapi/node-sdk` used ONLY by Holon's
// pinned fixture in CI when `node_modules` is not installed. It speaks the same
// Feishu HTTP REST, `/callback/ws/endpoint` discovery, RFC 6455 WebSocket, and
// pbbp2 binary frame protocol as `@larksuiteoapi/node-sdk` 1.77 so both this
// offline shim and the real SDK (via `HOLON_TEST_FEISHU_MCP_JS`) run against
// the exact same mock Feishu server.

function readVarint(buf, offset) {
  let value = 0;
  let shift = 0;
  let pos = offset;
  while (pos < buf.length) {
    const byte = buf[pos++];
    value += (byte & 0x7f) * (2 ** shift);
    if ((byte & 0x80) === 0) return { value, next: pos };
    shift += 7;
  }
  throw new Error("truncated varint");
}

function decodePbbp2Frame(buf) {
  let pos = 0;
  const headers = {};
  let payload = null;
  while (pos < buf.length) {
    const tag = readVarint(buf, pos);
    pos = tag.next;
    const field = Math.floor(tag.value / 8);
    const wire = tag.value & 7;
    if (wire === 0) {
      pos = readVarint(buf, pos).next;
    } else if (wire === 2) {
      const len = readVarint(buf, pos);
      pos = len.next;
      const slice = buf.subarray(pos, pos + len.value);
      pos += len.value;
      if (field === 5) {
        let hpos = 0;
        let key = "";
        let val = "";
        while (hpos < slice.length) {
          const htag = readVarint(slice, hpos);
          hpos = htag.next;
          const hfield = Math.floor(htag.value / 8);
          const hlen = readVarint(slice, hpos);
          hpos = hlen.next;
          const hval = slice.subarray(hpos, hpos + hlen.value).toString("utf8");
          hpos += hlen.value;
          if (hfield === 1) key = hval;
          else if (hfield === 2) val = hval;
        }
        if (key) headers[key] = val;
      } else if (field === 8) {
        payload = slice;
      }
    } else if (wire === 1) {
      pos += 8;
    } else if (wire === 5) {
      pos += 4;
    } else {
      break;
    }
  }
  return { headers, payload };
}

function withTenantToken(token) {
  return { tenantToken: token };
}

class Client {
  constructor(opts) {
    this.appId = opts.appId;
    this.appSecret = opts.appSecret;
    this.domain = String(opts.domain || "https://open.feishu.cn").replace(/\/+$/, "");
    this.disableTokenCache = Boolean(opts.disableTokenCache);
    this.cachedToken = null;
    this.im = {
      chat: {
        list: ({ params } = {}, options) => {
          const qs = new URLSearchParams();
          if (params?.page_size !== undefined) qs.set("page_size", String(params.page_size));
          if (params?.page_token) qs.set("page_token", String(params.page_token));
          const suffix = qs.toString() ? `?${qs.toString()}` : "";
          return this.request({ method: "GET", url: `/open-apis/im/v1/chats${suffix}` }, options);
        },
        get: ({ path }, options) =>
          this.request({ method: "GET", url: `/open-apis/im/v1/chats/${path.chat_id}` }, options),
      },
      message: {
        create: ({ params, data }, options) => {
          const qs = new URLSearchParams();
          if (params?.receive_id_type) qs.set("receive_id_type", String(params.receive_id_type));
          return this.request(
            { method: "POST", url: `/open-apis/im/v1/messages?${qs.toString()}`, data },
            options,
          );
        },
        reply: ({ path, data }, options) =>
          this.request(
            { method: "POST", url: `/open-apis/im/v1/messages/${path.message_id}/reply`, data },
            options,
          ),
        get: ({ path }, options) =>
          this.request({ method: "GET", url: `/open-apis/im/v1/messages/${path.message_id}` }, options),
        list: ({ params } = {}, options) => {
          const qs = new URLSearchParams();
          for (const [k, v] of Object.entries(params || {})) {
            if (v !== undefined) qs.set(k, String(v));
          }
          return this.request({ method: "GET", url: `/open-apis/im/v1/messages?${qs.toString()}` }, options);
        },
      },
    };
  }

  async resolveToken(options) {
    if (options && options.tenantToken) return options.tenantToken;
    if (this.cachedToken && !this.disableTokenCache) return this.cachedToken;
    const res = await fetch(`${this.domain}/open-apis/auth/v3/tenant_access_token/internal`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ app_id: this.appId, app_secret: this.appSecret }),
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok || data.code !== 0 || !data.tenant_access_token) {
      const err = new Error("tenant token failed");
      err.response = { status: res.status, data, headers: Object.fromEntries(res.headers.entries()) };
      throw err;
    }
    if (!this.disableTokenCache) this.cachedToken = data.tenant_access_token;
    return data.tenant_access_token;
  }

  async request(cfg, options) {
    const token = await this.resolveToken(options);
    const headers = {
      authorization: `Bearer ${token}`,
      ...(cfg.headers || {}),
    };
    let body;
    if (cfg.data !== undefined) {
      if (!headers["content-type"] && !headers["Content-Type"]) {
        headers["content-type"] = "application/json";
      }
      body = typeof cfg.data === "string" ? cfg.data : JSON.stringify(cfg.data);
    }
    const res = await fetch(`${this.domain}${cfg.url}`, {
      method: cfg.method || "GET",
      headers,
      body,
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) {
      const err = new Error(`HTTP ${res.status}`);
      err.response = { status: res.status, data, headers: Object.fromEntries(res.headers.entries()) };
      throw err;
    }
    return data;
  }
}

class EventDispatcher {
  constructor() {
    this.handlers = new Map();
  }
  register(map) {
    for (const [key, fn] of Object.entries(map || {})) {
      this.handlers.set(key, fn);
    }
    return this;
  }
  async _dispatch(envelope) {
    const header = envelope && typeof envelope.header === "object" ? envelope.header : {};
    const event = envelope && typeof envelope.event === "object" ? envelope.event : envelope;
    const type = header.event_type || event?.event_type;
    const handler = this.handlers.get(type);
    if (handler) {
      await handler({ ...header, ...event });
    }
  }
}

class WSClient {
  constructor(opts) {
    this.appId = opts.appId;
    this.appSecret = opts.appSecret;
    this.domain = String(opts.domain || "https://open.feishu.cn").replace(/\/+$/, "");
    this.autoReconnect = opts.autoReconnect !== false;
    this.onReady = opts.onReady;
    this.onReconnecting = opts.onReconnecting;
    this.onReconnected = opts.onReconnected;
    this.onError = opts.onError;
    this.closed = false;
    this.hasConnected = false;
    this.ws = null;
    this.timer = null;
    this.dispatcher = null;
    this.reconnectDelayMs = 150;
  }

  async start({ eventDispatcher }) {
    this.dispatcher = eventDispatcher;
    await this._connect();
  }

  async _connect() {
    if (this.closed) return;
    let url;
    try {
      const res = await fetch(`${this.domain}/callback/ws/endpoint`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ AppID: this.appId, AppSecret: this.appSecret }),
      });
      const body = await res.json();
      if (!res.ok || body.code !== 0 || !body.data?.URL) {
        throw new Error("ws endpoint discovery failed");
      }
      url = body.data.URL;
      const interval = body.data.ClientConfig?.ReconnectInterval;
      if (typeof interval === "number" && interval > 0) {
        this.reconnectDelayMs = Math.min(interval * 1000, 1_000);
      }
    } catch {
      if (this.closed) return;
      this.onError?.();
      this._scheduleReconnect();
      return;
    }

    if (this.closed) return;
    const ws = new globalThis.WebSocket(url);
    ws.binaryType = "arraybuffer";
    this.ws = ws;

    ws.addEventListener("open", () => {
      if (this.closed || this.ws !== ws) {
        try { ws.close(); } catch {}
        return;
      }
      if (this.hasConnected) this.onReconnected?.();
      else {
        this.hasConnected = true;
        this.onReady?.();
      }
    });

    ws.addEventListener("message", async (ev) => {
      if (this.closed || this.ws !== ws) return;
      try {
        const raw = ev.data instanceof ArrayBuffer
          ? Buffer.from(ev.data)
          : Buffer.isBuffer(ev.data)
            ? ev.data
            : Buffer.from(String(ev.data));
        const frame = decodePbbp2Frame(raw);
        if (frame.headers.type === "event" && frame.payload) {
          const parsed = JSON.parse(frame.payload.toString("utf8"));
          await this.dispatcher?._dispatch(parsed);
        }
      } catch {
        // Ignore malformed test frames.
      }
    });

    ws.addEventListener("close", () => {
      if (this.ws === ws) this.ws = null;
      if (this.closed) return;
      if (this.autoReconnect) {
        this.onReconnecting?.();
        this._scheduleReconnect();
      } else {
        this.onError?.();
      }
    });

    ws.addEventListener("error", () => {
      if (this.closed || this.ws !== ws) return;
      // Close event will trigger reconnect.
    });
  }

  _scheduleReconnect() {
    if (this.closed || this.timer) return;
    this.timer = setTimeout(() => {
      this.timer = null;
      void this._connect();
    }, this.reconnectDelayMs);
    if (typeof this.timer.unref === "function") this.timer.unref();
  }

  close() {
    this.closed = true;
    if (this.timer) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    const ws = this.ws;
    this.ws = null;
    if (ws) {
      try { ws.close(); } catch {}
    }
  }
}

module.exports = { Client, EventDispatcher, WSClient, withTenantToken };
