import { apiFetch, postJson } from '../api';

export type Style = 'papercraft' | 'minimal';
interface AppearanceDto {
  style: Style;
  reduce_motion: boolean;
}

const STORE_KEY = 'loghub.appearance';

/** Last applied choice, kept in this browser so a reload shows the right style at once. */
function stored(): Partial<AppearanceDto> {
  try {
    const v = JSON.parse(globalThis.localStorage?.getItem(STORE_KEY) ?? 'null');
    return {
      style: v?.style === 'minimal' || v?.style === 'papercraft' ? v.style : undefined,
      reduce_motion: typeof v?.reduce_motion === 'boolean' ? v.reduce_motion : undefined,
    };
  } catch {
    return {};
  }
}

export class Appearance {
  style = $state<Style>('papercraft');
  reduceMotion = $state(false);
  private mq: MediaQueryList | null = null;

  constructor() {
    const s = stored();
    this.style = s.style ?? 'papercraft';
    this.reduceMotion = s.reduce_motion ?? false;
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
        JSON.stringify({ style: this.style, reduce_motion: this.reduceMotion }),
      );
    } catch {
      /* storage blocked: the hub's copy still applies after login */
    }
  }

  async load(): Promise<void> {
    const a = await apiFetch<AppearanceDto>('/api/v1/settings/appearance');
    this.style = a.style;
    this.reduceMotion = a.reduce_motion;
    this.apply();
  }

  async save(style: Style, reduceMotion: boolean): Promise<void> {
    const a = await postJson<AppearanceDto>(
      '/api/v1/settings/appearance',
      { style, reduce_motion: reduceMotion },
      'PUT',
    );
    this.style = a.style ?? style;
    this.reduceMotion = a.reduce_motion ?? reduceMotion;
    this.apply();
  }
}

export const appearance = new Appearance();
