import { apiFetch, postJson } from '../api';

export type Style = 'papercraft' | 'minimal';
interface AppearanceDto {
  style: Style;
  reduce_motion: boolean;
  hide_stopped: boolean;
  trays_closed: boolean;
}

/** What the Appearance page saves. */
export interface AppearanceValues {
  style: Style;
  reduceMotion: boolean;
  hideStopped: boolean;
  traysClosed: boolean;
}

const STORE_KEY = 'loghub.appearance';

/** Last applied choice, kept in this browser so a reload shows the right style at once. */
function stored(): Partial<AppearanceDto> {
  try {
    const v = JSON.parse(globalThis.localStorage?.getItem(STORE_KEY) ?? 'null');
    return {
      style: v?.style === 'minimal' || v?.style === 'papercraft' ? v.style : undefined,
      reduce_motion: typeof v?.reduce_motion === 'boolean' ? v.reduce_motion : undefined,
      hide_stopped: typeof v?.hide_stopped === 'boolean' ? v.hide_stopped : undefined,
      trays_closed: typeof v?.trays_closed === 'boolean' ? v.trays_closed : undefined,
    };
  } catch {
    return {};
  }
}

export class Appearance {
  style = $state<Style>('papercraft');
  reduceMotion = $state(false);
  /** Stopped guests and containers stay off the board. */
  hideStopped = $state(true);
  /** Guest trays start folded shut. */
  traysClosed = $state(true);
  private mq: MediaQueryList | null = null;

  constructor() {
    const s = stored();
    this.style = s.style ?? 'papercraft';
    this.reduceMotion = s.reduce_motion ?? false;
    this.hideStopped = s.hide_stopped ?? true;
    this.traysClosed = s.trays_closed ?? true;
  }

  /** True when motion is off: the setting or the OS preference. */
  get motionReduced(): boolean {
    return this.reduceMotion || (this.mq?.matches ?? false);
  }

  private watchOs(): void {
    if (this.mq || !globalThis.matchMedia) return;
    this.mq = globalThis.matchMedia('(prefers-reduced-motion: reduce)');
    this.mq.addEventListener?.('change', () => this.apply());
  }

  apply(): void {
    const el = globalThis.document?.documentElement;
    if (!el) return;
    this.watchOs();
    el.dataset.style = this.style;
    el.dataset.motion = this.motionReduced ? 'reduce' : 'full';
    try {
      globalThis.localStorage?.setItem(
        STORE_KEY,
        JSON.stringify({
          style: this.style,
          reduce_motion: this.reduceMotion,
          hide_stopped: this.hideStopped,
          trays_closed: this.traysClosed,
        }),
      );
    } catch {
      /* storage blocked: the hub's copy still applies after login */
    }
  }

  /** The hub's copy has been read (or could not be): the board options are final. */
  loaded = $state(false);

  async load(): Promise<void> {
    try {
      const a = await apiFetch<AppearanceDto>('/api/v1/settings/appearance');
      this.style = a.style;
      this.reduceMotion = a.reduce_motion;
      this.hideStopped = a.hide_stopped ?? true;
      this.traysClosed = a.trays_closed ?? true;
      this.apply();
    } finally {
      this.loaded = true;
    }
  }

  async save(v: AppearanceValues): Promise<void> {
    const a = await postJson<AppearanceDto>(
      '/api/v1/settings/appearance',
      {
        style: v.style,
        reduce_motion: v.reduceMotion,
        hide_stopped: v.hideStopped,
        trays_closed: v.traysClosed,
      },
      'PUT',
    );
    this.style = a.style ?? v.style;
    this.reduceMotion = a.reduce_motion ?? v.reduceMotion;
    this.hideStopped = a.hide_stopped ?? v.hideStopped;
    this.traysClosed = a.trays_closed ?? v.traysClosed;
    this.apply();
  }
}

export const appearance = new Appearance();
