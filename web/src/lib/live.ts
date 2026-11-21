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

export class LiveClient {
  private ws: WebSocket | null = null;
  private ids: number[] = [];
  private delay = MIN_DELAY_MS;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private closed = false;

  constructor(
    private url: string,
    private handlers: LiveHandlers,
  ) {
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
    this.ws?.close();
    this.ws = null;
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
    ws.onopen = () => {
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
      this.timer = setTimeout(() => {
        this.timer = null;
        this.connect();
      }, this.delay);
      this.delay = Math.min(this.delay * 2, MAX_DELAY_MS);
    };
  }
}
