<script lang="ts">
  /*
   * The signed-in shell: the sidebar note (pinned to the camera) and the
   * pages, each its own felt board. Navigating slides from one board to the
   * next (lib/slide.ts); while a slide runs both boards are in the DOM, the
   * leaving one inert and hidden from assistive tech. When it lands, focus
   * goes to the new page's heading. A sheet left open (back/forward while
   * reading a log) is folded away first, then the page slides.
   */
  import { onMount, tick, untrack } from 'svelte';
  import Wordmark from '../components/Wordmark.svelte';
  import { router, navigate } from '../lib/router.svelte';
  import {
    canAnimate,
    direction,
    modeFor,
    move,
    moveDesk,
    readState,
    retarget,
    settled,
    slideMarker,
    stop,
    timingNow,
    viewOf,
    REST,
    SHADOW_ROOM,
    type Marker,
    type PagePath,
  } from '../lib/slide';
  import { appearance } from '../lib/stores/appearance.svelte';
  import { session } from '../lib/stores/session.svelte';
  import Dashboard from './Dashboard.svelte';
  import SourcesSettings from './SourcesSettings.svelte';
  import AppearanceSettings from './AppearanceSettings.svelte';
  import SecuritySettings from './SecuritySettings.svelte';
  import NotificationsSettings from './NotificationsSettings.svelte';
  import ApiPage from './ApiPage.svelte';

  const settings = [
    { to: '/settings/sources', label: 'Sources' },
    { to: '/settings/appearance', label: 'Appearance' },
    { to: '/settings/security', label: 'Security' },
    { to: '/settings/notifications', label: 'Notifications' },
  ];
  let menuOpen = $state(false);

  function go(e: MouseEvent, to: string) {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
    e.preventDefault();
    menuOpen = false;
    navigate(to);
  }

  /** In-app links inside views (`<a data-nav>`) use the router too. */
  function onclick(e: MouseEvent) {
    const a = (e.target as Element | null)?.closest?.('a[data-nav]');
    if (a instanceof HTMLAnchorElement) go(e, a.pathname);
  }

  // ---------- pages and slides ----------

  interface Page {
    id: number;
    path: PagePath;
    leaving: boolean;
    /** Leaving pages are taken out of the flow and held where they were, px from the deck's top. */
    top: number | null;
  }
  let nextId = 1;
  let pages = $state<Page[]>([{ id: 0, path: viewOf(untrack(() => router.path)), leaving: false, top: null }]);
  let moving = $state(false);
  let deck: HTMLElement;
  let links: HTMLElement;
  /** The view the shell shows or is sliding to. */
  let shown: PagePath = untrack(() => pages[0].path);
  let seq = 0;
  let marker: Marker | null = null;
  let alive = true;

  const pageEl = (id: number) => deck?.querySelector<HTMLElement>(`[data-page-id="${id}"]`) ?? null;
  const linkFor = (path: string) => links?.querySelector<HTMLElement>(`a[href="${path}"]`) ?? null;
  const desk = () => document.querySelector<HTMLElement>('[data-camera]');

  /** Resolves once an open sheet has folded away (or at once when none is open). */
  function sheetClosed(): Promise<void> | null {
    const d = document.querySelector<HTMLDialogElement>('dialog.sheet-dialog[open]');
    if (!d) return null;
    return new Promise((resolve) => {
      const t = setTimeout(resolve, 2500);
      d.addEventListener(
        'close',
        () => {
          clearTimeout(t);
          resolve();
        },
        { once: true },
      );
      // The sheet's own Esc path: fold back into the box.
      d.dispatchEvent(new Event('cancel', { cancelable: true }));
    });
  }

  function focusHeading(el: HTMLElement) {
    if (el.contains(document.activeElement) && document.activeElement !== el) return;
    if (document.querySelector('dialog[open]')) return;
    const h = el.querySelector<HTMLElement>('h1');
    if (!h) return;
    if (!h.hasAttribute('tabindex')) h.setAttribute('tabindex', '-1');
    h.focus({ preventScroll: true });
  }

  function slideTo(path: string) {
    const view = viewOf(path);
    if (view === shown) return;
    const from = shown;
    shown = view;
    const my = ++seq;
    const t = timingNow();
    // The tape moves with the click, even while a sheet still folds away.
    marker = slideMarker(marker, linkFor(from), linkFor(view), t);
    const wait = sheetClosed();
    if (wait)
      void wait.then(() => {
        if (alive && my === seq) void run(view, from, my);
      });
    else void run(view, from, my);
  }

  async function run(view: PagePath, from: PagePath, my: number) {
    const mode = modeFor();
    const t = timingNow(mode);
    if (!canAnimate()) {
      pages = [{ id: nextId++, path: view, leaving: false, top: null }];
      moveDesk(desk(), mode, view, null);
      await tick();
      scrollTo(0, 0);
      const el = pageEl(pages[0].id);
      if (el) focusHeading(el);
      return;
    }
    const step = deck.getBoundingClientRect().right + SHADOW_ROOM;
    const live = pages.map((p) => {
      const el = pageEl(p.id);
      return { page: p, el, offset: el?.offsetTop ?? 0, state: el ? readState(el) : REST };
    });
    const plan = retarget(
      mode,
      direction(from, view),
      step,
      live.map((l) => ({ id: l.page.id, path: l.page.path, state: l.state })),
      view,
    );
    const sy = scrollY;
    const reused = live.find((l) => l.page.id === plan.reuse);
    // Keep the target where it is on screen: a fresh page starts at the top,
    // a reused one keeps its own scroll.
    const scroll = reused ? Math.max(0, sy - reused.offset) : 0;
    const enterId = plan.reuse ?? nextId++;
    pages = [
      ...live.map((l) =>
        l.page.id === plan.reuse
          ? { ...l.page, leaving: false, top: null }
          : { ...l.page, leaving: true, top: l.offset - sy + scroll },
      ),
      ...(plan.reuse === null ? [{ id: enterId, path: view, leaving: false, top: null }] : []),
    ];
    moving = true;
    await tick();
    if (!alive || my !== seq) return;
    if (scrollY !== scroll) scrollTo(0, scroll);

    const anims: Animation[] = [];
    const origin = (el: HTMLElement) => `50% ${(scroll + innerHeight / 2 - deck.offsetTop - el.offsetTop).toFixed(0)}px`;
    for (const l of live) {
      if (!l.el) continue;
      stop(l.el);
      l.el.style.transformOrigin = origin(l.el);
      anims.push(...move(l.el, l.state, plan.to.get(l.page.id)!, t));
    }
    const target = pageEl(enterId);
    if (target && plan.reuse === null) {
      target.style.transformOrigin = origin(target);
      anims.push(...move(target, plan.enter, plan.to.get(enterId) ?? REST, t));
    }
    const d = moveDesk(desk(), mode, view, t);
    if (d) anims.push(d);

    await settled(anims);
    if (!alive || my !== seq) return;
    pages = pages.filter((p) => p.id === enterId);
    moving = false;
    await tick();
    const el = pageEl(enterId);
    if (el) {
      stop(el);
      el.style.transformOrigin = '';
      focusHeading(el);
    }
  }

  $effect(() => {
    const p = router.path;
    untrack(() => slideTo(p));
  });

  // The desk's rest offset follows the style and motion settings.
  $effect(() => {
    void appearance.style;
    void appearance.reduceMotion;
    untrack(() => {
      if (!moving) moveDesk(desk(), modeFor(), shown, null);
    });
  });

  onMount(() => {
    // Every page starts at its top; the slide handles back and forward itself.
    const restore = history.scrollRestoration;
    history.scrollRestoration = 'manual';
    moveDesk(desk(), modeFor(), shown, null);
    return () => {
      alive = false;
      history.scrollRestoration = restore;
      const d = desk();
      if (d) d.style.translate = '';
    };
  });
</script>

<div class="shell">
  <nav class="side" aria-label="Main" class:is-open={menuOpen}>
    <div class="side-card">
      <a href="/" class="side-home" onclick={(e) => go(e, '/')} aria-label="Loghub, dashboard"><Wordmark /></a>
      <button type="button" class="btn side-menu" aria-expanded={menuOpen} aria-controls="side-links" onclick={() => (menuOpen = !menuOpen)}>
        Menu
      </button>
      <div class="side-links" id="side-links" bind:this={links}>
        <ul>
          <li><a href="/" aria-current={router.path === '/' ? 'page' : undefined} onclick={(e) => go(e, '/')}>Dashboard</a></li>
        </ul>
        <p class="side-group">Settings</p>
        <ul>
          {#each settings as l (l.to)}
            <li>
              <a href={l.to} aria-current={router.path === l.to ? 'page' : undefined} onclick={(e) => go(e, l.to)}>{l.label}</a>
            </li>
          {/each}
        </ul>
        <ul class="side-solo">
          <li><a href="/connect" aria-current={router.path === '/connect' ? 'page' : undefined} onclick={(e) => go(e, '/connect')}>API</a></li>
        </ul>
        <button type="button" class="btn btn-quiet side-out" onclick={() => session.logout()}>Sign out</button>
      </div>
    </div>
  </nav>
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
  <main class="deck" {onclick} bind:this={deck}>
    {#each pages as p (p.id)}
      <div
        class="felt"
        class:is-leaving={p.leaving}
        class:is-moving={moving}
        data-page={p.path}
        data-page-id={p.id}
        inert={p.leaving}
        aria-hidden={p.leaving ? 'true' : undefined}
        style:top={p.top === null ? undefined : `${p.top}px`}
      >
        {#if p.path === '/settings/sources'}
          <SourcesSettings />
        {:else if p.path === '/settings/appearance'}
          <AppearanceSettings />
        {:else if p.path === '/settings/security'}
          <SecuritySettings />
        {:else if p.path === '/settings/notifications'}
          <NotificationsSettings />
        {:else if p.path === '/connect'}
          <ApiPage />
        {:else}
          <Dashboard />
        {/if}
      </div>
    {/each}
  </main>
</div>
