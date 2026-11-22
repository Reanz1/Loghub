import type { LinesMsg, MetricsMsg } from './types';

export interface LiveHandlers {
  onLines(msg: LinesMsg): void;
  onMetrics(msg: MetricsMsg): void;
  onInventoryChanged(): void;
  /** Called on every (re)open and on a `resync` message: reload everything. */
  onResync(): void;
  onStatus?(connected: boolean): void;
}

const MIN_DELAY_MS = 1000;
const MAX_DELAY_MS = 30_000;

/** `wss://` URL of the live socket on the page's own origin. */
export function liveUrl(loc: Pick<Location, 'protocol' | 'host'> = location): string {
  return `${loc.protocol === 'https:' ? 'wss:' : 'ws:'}//${loc.host}/api/v1/live`;
}

/** Page visibility source; injectable for tests. */
export interface VisibilitySource {
  hidden(): boolean;
  subscribe(cb: () => void): () => void;
}

export interface LiveOptions {
  /** Called when a socket closed without ever opening; true = session still valid. */
  checkSession?: () => Promise<boolean>;
  /** Called when checkSession says the session is gone; the client then stops. */
  onLoggedOut?: () => void;
  visibility?: VisibilitySource;
}

const documentVisibility = (): VisibilitySource | undefined =>
  globalThis.document
    ? {
        hidden: () => document.visibilityState === 'hidden',
        subscribe: (cb) => {
          document.addEventListener('visibilitychange', cb);
          return () => document.removeEventListener('visibilitychange', cb);
        },
      }
    : undefined;

export class LiveClient {
  private vis: VisibilitySource | undefined;
  private unsubVis: (() => void) | null = null;
  private ws: WebSocket | null = null;
  private ids: number[] = [];
  private delay = MIN_DELAY_MS;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private closed = false;

  constructor(
    private url: string,
    private handlers: LiveHandlers,
    private opts: LiveOptions = {},
  ) {
    this.vis = opts.visibility ?? documentVisibility();
    this.unsubVis =
      this.vis?.subscribe(() => {
        if (this.closed || this.vis!.hidden()) return;
        // Visible again: reconnect now with a fresh backoff.
        if (this.ws) return;
        if (this.timer) clearTimeout(this.timer);
        this.timer = null;
        this.delay = MIN_DELAY_MS;
        this.connect();
      }) ?? null;
    this.connect();
  }

  subscribe(ids: number[]): void {
    this.ids = ids.slice(0, 500);
    this.sendSubscription();
  }

  close(): void {
    this.closed = true;
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    this.unsubVis?.();
    this.unsubVis = null;
    const ws = this.ws;
    this.ws = null;
    ws?.close();
  }

  private sendSubscription(): void {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify({ subscribe: this.ids }));
    }
  }

  private connect(): void {
    if (this.closed) return;
    const ws = new WebSocket(this.url);
    this.ws = ws;
    let opened = false;
    ws.onopen = () => {
      opened = true;
      this.delay = MIN_DELAY_MS;
      this.sendSubscription();
      this.handlers.onStatus?.(true);
      this.handlers.onResync();
    };
    ws.onmessage = (ev) => {
      let msg: { type?: string };
      try {
        msg = JSON.parse(String(ev.data));
      } catch {
        return;
      }
      switch (msg.type) {
        case 'lines':
          this.handlers.onLines(msg as LinesMsg);
          break;
        case 'metrics':
          this.handlers.onMetrics(msg as MetricsMsg);
          break;
        case 'inventory_changed':
          this.handlers.onInventoryChanged();
          break;
        case 'resync':
          this.handlers.onResync();
          break;
      }
    };
    ws.onclose = () => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.handlers.onStatus?.(false);
      if (this.closed) return;
      if (!opened && this.opts.checkSession) {
        // The browser cannot see the upgrade status; ask the API instead.
        this.opts
          .checkSession()
          .catch(() => true)
          .then((ok) => {
            if (this.closed) return;
            if (!ok) {
              this.close();
              this.opts.onLoggedOut?.();
            } else this.scheduleReconnect();
          });
        return;
      }
      this.scheduleReconnect();
    };
  }

  private scheduleReconnect(): void {
    if (this.closed || this.timer || this.ws) return;
    if (this.vis?.hidden()) return; // paused; the visibility handler resumes
    this.timer = setTimeout(() => {
      this.timer = null;
      this.connect();
    }, this.delay);
    this.delay = Math.min(this.delay * 2, MAX_DELAY_MS);
  }
}
