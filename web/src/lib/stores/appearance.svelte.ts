import { apiFetch, postJson } from '../api';

export type Style = 'papercraft' | 'minimal';
interface AppearanceDto {
  style: Style;
  reduce_motion: boolean;
}

export class Appearance {
  style = $state<Style>('papercraft');
  reduceMotion = $state(false);
  private mq: MediaQueryList | null = null;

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
