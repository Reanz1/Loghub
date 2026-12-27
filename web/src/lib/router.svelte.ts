/** Tiny History API router. The hub serves index.html for every non-API path. */

export const ROUTES = [
  '/setup',
  '/login',
  '/',
  '/settings/sources',
  '/settings/appearance',
  '/settings/security',
  '/settings/notifications',
  '/connect',
] as const;
export type RoutePath = (typeof ROUTES)[number];

/** Maps any pathname to a known route; unknown paths fall back to `/`. */
export function normalize(pathname: string): RoutePath {
  const p = pathname.length > 1 ? pathname.replace(/\/+$/, '') : pathname;
  return (ROUTES as readonly string[]).includes(p) ? (p as RoutePath) : '/';
}

class Router {
  path = $state<RoutePath>(normalize(globalThis.location?.pathname ?? '/'));

  constructor() {
    globalThis.addEventListener?.('popstate', () => {
      this.path = normalize(location.pathname);
    });
  }

  navigate(to: string, replace = false): void {
    const next = normalize(to);
    if (globalThis.history) {
      if (replace) history.replaceState(null, '', next);
      else if (location.pathname !== next) history.pushState(null, '', next);
    }
    this.path = next;
  }
}

export const router = new Router();
export const navigate = (to: string, replace = false) => router.navigate(to, replace);
