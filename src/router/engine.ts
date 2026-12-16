import {
  defineComponent,
  h,
  inject,
  markRaw,
  reactive,
  shallowRef,
  type App,
  type Component,
  type InjectionKey,
  type ShallowRef,
} from 'vue';

export type RouteRecordName = string | symbol;
export type LocationQueryValue = string | null;
export type LocationQuery = Record<string, LocationQueryValue | LocationQueryValue[]>;
export type LocationQueryValueRaw = string | number | null | undefined;
export type LocationQueryRaw = Record<string, LocationQueryValueRaw | LocationQueryValueRaw[]>;
export type RouteParams = Record<string, string | string[]>;
export type RouteParamsRaw = Record<string, string | number | (string | number)[]>;

export type LazyComponent = () => Promise<Component | { default: Component }>;
export type RouteComponent = Component | LazyComponent;

export type HistoryState = Record<string, unknown>;

export interface RouteLocationObject {
  path?: string;
  name?: RouteRecordName;
  params?: RouteParamsRaw;
  query?: LocationQueryRaw;
  hash?: string;
  replace?: boolean;
  state?: HistoryState;
}

export type RouteLocationRaw = string | RouteLocationObject;

export interface RouteRecordRaw {
  path: string;
  name?: RouteRecordName;
  component?: RouteComponent;
  redirect?: RouteLocationRaw | ((to: RouteLocationNormalizedLoaded) => RouteLocationRaw);
  meta?: Record<string, unknown>;
}

export interface RouteLocationNormalizedLoaded {
  name: RouteRecordName | null | undefined;
  path: string;
  fullPath: string;
  params: RouteParams;
  query: LocationQuery;
  hash: string;
  matched: RouteRecordRaw[];
  meta: Record<string, unknown>;
}

export interface RouteLocationResolved extends RouteLocationNormalizedLoaded {
  href: string;
}

export type NavigationGuardReturn = void | boolean | RouteLocationRaw;
export type NavigationGuard = (
  to: RouteLocationNormalizedLoaded,
  from: RouteLocationNormalizedLoaded,
) => NavigationGuardReturn | Promise<NavigationGuardReturn>;
export type NavigationHookAfter = (
  to: RouteLocationNormalizedLoaded,
  from: RouteLocationNormalizedLoaded,
) => unknown;

export interface RouterHistory {
  readonly base: string;
  readonly location: string;
  readonly state: HistoryState;
  push(to: string, data?: HistoryState): void;
  replace(to: string, data?: HistoryState): void;
  go(delta: number): void;
  subscribe(callback: () => void): () => void;
  destroy(): void;
}

export interface RouterOptions {
  history: RouterHistory;
  routes: readonly RouteRecordRaw[];
}

export interface Router {
  readonly currentRoute: ShallowRef<RouteLocationNormalizedLoaded>;
  readonly options: RouterOptions;
  push(to: RouteLocationRaw): Promise<void>;
  replace(to: RouteLocationRaw): Promise<void>;
  back(): void;
  forward(): void;
  go(delta: number): void;
  beforeEach(guard: NavigationGuard): () => void;
  afterEach(hook: NavigationHookAfter): () => void;
  addRoute(route: RouteRecordRaw): () => void;
  removeRoute(name: RouteRecordName): void;
  hasRoute(name: RouteRecordName): boolean;
  getRoutes(): RouteRecordRaw[];
  resolve(to: RouteLocationRaw): RouteLocationResolved;
  isReady(): Promise<void>;
  install(app: App): void;
}

interface CompiledRoute {
  record: RouteRecordRaw;
  regex: RegExp;
  params: string[];
  resolved?: Component;
}

const ROUTER_KEY: InjectionKey<Router> = Symbol('satchel-router');
const ROUTE_KEY: InjectionKey<RouteLocationNormalizedLoaded> = Symbol('satchel-route');

const START_LOCATION: RouteLocationNormalizedLoaded = Object.freeze({
  name: undefined,
  path: '/',
  fullPath: '/',
  params: Object.freeze({}),
  query: Object.freeze({}),
  hash: '',
  matched: [],
  meta: Object.freeze({}),
});

function normalizeBase(base = ''): string {
  if (!base || base === '/') return '';
  const withLead = base.startsWith('/') ? base : `/${base}`;
  return withLead.endsWith('/') ? withLead.slice(0, -1) : withLead;
}

function safeDecode(value: string): string {
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
}

function escapeRegex(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function compileRoute(record: RouteRecordRaw): CompiledRoute {
  const params: string[] = [];
  const clean = record.path === '/' ? '/' : record.path.replace(/\/+$/, '');
  const parts = clean === '/' ? [] : clean.slice(1).split('/');
  let pattern = '^';
  if (parts.length === 0) {
    pattern += '\\/';
  } else {
    for (const part of parts) {
      if (part.startsWith(':')) {
        const catchAll = /^:([A-Za-z0-9_]+)\(\.\*\)\*?$/.exec(part);
        if (catchAll?.[1]) {
          params.push(catchAll[1]);
          pattern += '(?:\\/(.*))?';
        } else {
          const name = part.slice(1).replace(/\?$/, '');
          params.push(name);
          pattern += part.endsWith('?') ? '(?:\\/([^/]+))?' : '\\/([^/]+)';
        }
      } else {
        pattern += `\\/${escapeRegex(part)}`;
      }
    }
  }
  pattern += '\\/?$';
  return { record, regex: new RegExp(pattern, 'i'), params };
}

function parseUrl(input: string): { path: string; query: LocationQuery; hash: string } {
  let rest = input || '/';
  let hash = '';
  const hashIdx = rest.indexOf('#');
  if (hashIdx >= 0) {
    hash = rest.slice(hashIdx);
    rest = rest.slice(0, hashIdx);
  }
  let search = '';
  const qIdx = rest.indexOf('?');
  if (qIdx >= 0) {
    search = rest.slice(qIdx + 1);
    rest = rest.slice(0, qIdx);
  }
  const path = rest.startsWith('/') ? rest : `/${rest}`;
  const query: LocationQuery = {};
  if (search) {
    const sp = new URLSearchParams(search);
    for (const [key, value] of sp.entries()) {
      const existing = query[key];
      if (existing === undefined) query[key] = value;
      else if (Array.isArray(existing)) existing.push(value);
      else query[key] = [existing, value];
    }
  }
  return { path, query, hash };
}

function normalizeQuery(raw?: LocationQueryRaw): LocationQuery {
  const out: LocationQuery = {};
  if (!raw) return out;
  for (const [key, value] of Object.entries(raw)) {
    if (value === undefined) continue;
    if (Array.isArray(value)) {
      const items = value
        .filter((v): v is string | number | null => v !== undefined)
        .map((v) => (v === null ? null : String(v)));
      if (items.length > 0) out[key] = items;
    } else {
      out[key] = value === null ? null : String(value);
    }
  }
  return out;
}

function stringifyQuery(query: LocationQuery): string {
  const parts: string[] = [];
  for (const [key, value] of Object.entries(query)) {
    const encKey = encodeURIComponent(key);
    const values = Array.isArray(value) ? value : [value];
    for (const item of values) {
      if (item === null) parts.push(encKey);
      else parts.push(`${encKey}=${encodeURIComponent(item)}`);
    }
  }
  return parts.length > 0 ? `?${parts.join('&')}` : '';
}

function buildPath(pattern: string, params?: RouteParamsRaw): string {
  if (!params) return pattern;
  return pattern.replace(/:([A-Za-z0-9_]+)(?:\(\.\*\)\*?)?\??/g, (_, key: string) => {
    const raw = params[key];
    if (raw === undefined) return '';
    if (Array.isArray(raw)) return raw.map((v) => encodeURIComponent(String(v))).join('/');
    return encodeURIComponent(String(raw));
  });
}

function isLazyComponent(comp: RouteComponent | undefined): comp is LazyComponent {
  return typeof comp === 'function' && !('setup' in comp) && !('render' in comp);
}

function statePosition(state: unknown): number {
  const pos = (state as { position?: unknown } | null | undefined)?.position;
  return typeof pos === 'number' && Number.isFinite(pos) ? pos : 0;
}

export function createWebHistory(base = ''): RouterHistory {
  const normBase = normalizeBase(base);
  const listeners = new Set<() => void>();

  function readLocation(): string {
    if (typeof window === 'undefined') return '/';
    let pathname = window.location.pathname || '/';
    if (normBase && pathname.startsWith(normBase)) {
      pathname = pathname.slice(normBase.length) || '/';
    }
    return `${pathname}${window.location.search}${window.location.hash}`;
  }

  const onPopState = () => {
    for (const cb of listeners) cb();
  };
  if (typeof window !== 'undefined') {
    window.addEventListener('popstate', onPopState);
  }

  return {
    base: normBase,
    get location() {
      return readLocation();
    },
    get state() {
      return (typeof window !== 'undefined' && window.history.state && typeof window.history.state === 'object'
        ? (window.history.state as HistoryState)
        : {});
    },
    push(to: string, data?: HistoryState) {
      if (typeof window === 'undefined') return;
      const position = statePosition(window.history.state) + 1;
      window.history.pushState({ ...data, current: to, position }, '', normBase + to);
    },
    replace(to: string, data?: HistoryState) {
      if (typeof window === 'undefined') return;
      const prev = window.history.state;
      const position = prev && typeof (prev as { position?: unknown }).position === 'number'
        ? (prev as { position: number }).position
        : Math.max(0, window.history.length - 1);
      const baseState = prev && typeof prev === 'object' ? (prev as Record<string, unknown>) : {};
      window.history.replaceState({ ...baseState, ...data, current: to, position }, '', normBase + to);
    },
    go(delta: number) {
      if (typeof window !== 'undefined') window.history.go(delta);
    },
    subscribe(callback: () => void) {
      listeners.add(callback);
      return () => { listeners.delete(callback); };
    },
    destroy() {
      listeners.clear();
      if (typeof window !== 'undefined') {
        window.removeEventListener('popstate', onPopState);
      }
    },
  };
}

export function createMemoryHistory(base = ''): RouterHistory {
  const normBase = normalizeBase(base);
  const queue: string[] = [''];
  const states: HistoryState[] = [{}];
  let position = 0;
  const listeners = new Set<() => void>();

  return {
    base: normBase,
    get location() {
      return queue[position] ?? '';
    },
    get state() {
      return states[position] ?? {};
    },
    push(to: string, data?: HistoryState) {
      queue.splice(position + 1);
      states.splice(position + 1);
      queue.push(to);
      states.push({ ...data });
      position = queue.length - 1;
    },
    replace(to: string, data?: HistoryState) {
      queue[position] = to;
      states[position] = { ...states[position], ...data };
    },
    go(delta: number) {
      const next = Math.max(0, Math.min(queue.length - 1, position + delta));
      if (next === position) return;
      position = next;
      for (const cb of listeners) cb();
    },
    subscribe(callback: () => void) {
      listeners.add(callback);
      return () => { listeners.delete(callback); };
    },
    destroy() {
      listeners.clear();
    },
  };
}

export function createRouter(options: RouterOptions): Router {
  const { history } = options;
  const compiled: CompiledRoute[] = options.routes.map(compileRoute);
  const beforeGuards = new Set<NavigationGuard>();
  const afterHooks = new Set<NavigationHookAfter>();
  const currentRoute = shallowRef<RouteLocationNormalizedLoaded>(START_LOCATION);
  const resolvedComponents = new WeakMap<RouteRecordRaw, Component>();

  let started = false;
  let initialNav: Promise<void> | null = null;
  let navId = 0;
  let stopHistoryListen: (() => void) | null = null;

  function findCompiledByName(name: RouteRecordName): CompiledRoute | undefined {
    return compiled.find((entry) => entry.record.name === name);
  }

  function matchPath(path: string): { entry: CompiledRoute; params: RouteParams } | null {
    for (const entry of compiled) {
      const m = entry.regex.exec(path);
      if (!m) continue;
      const params: RouteParams = {};
      entry.params.forEach((key, idx) => {
        const val = m[idx + 1];
        if (val !== undefined) params[key] = safeDecode(val);
      });
      return { entry, params };
    }
    return null;
  }

  function resolveInternal(to: RouteLocationRaw): {
    route: RouteLocationResolved;
    entry: CompiledRoute | null;
  } {
    let path = '/';
    let query: LocationQuery = {};
    let hash = '';
    let entry: CompiledRoute | null = null;
    let params: RouteParams = {};

    if (typeof to === 'string') {
      const parsed = parseUrl(to);
      path = parsed.path;
      query = parsed.query;
      hash = parsed.hash;
      const matched = matchPath(path);
      if (matched) {
        entry = matched.entry;
        params = matched.params;
      }
    } else if (to.name !== undefined) {
      entry = findCompiledByName(to.name) ?? null;
      if (entry) {
        path = buildPath(entry.record.path, to.params);
        if (to.params) {
          for (const [k, v] of Object.entries(to.params)) {
            params[k] = Array.isArray(v) ? v.map(String) : String(v);
          }
        }
      } else {
        path = to.path ?? '/';
      }
      query = normalizeQuery(to.query);
      hash = to.hash ?? '';
    } else {
      const parsed = parseUrl(to.path ?? currentRoute.value.path);
      path = parsed.path;
      query = to.query !== undefined ? normalizeQuery(to.query) : parsed.query;
      hash = to.hash ?? parsed.hash;
      const matched = matchPath(path);
      if (matched) {
        entry = matched.entry;
        params = matched.params;
      }
    }

    const fullPath = `${path}${stringifyQuery(query)}${hash}`;
    const route: RouteLocationResolved = {
      name: entry?.record.name,
      path,
      fullPath,
      params,
      query,
      hash,
      matched: entry ? [entry.record] : [],
      meta: entry?.record.meta ? { ...entry.record.meta } : {},
      href: history.base + fullPath,
    };
    return { route, entry };
  }

  async function resolveComponent(entry: CompiledRoute | null): Promise<void> {
    if (!entry) return;
    const comp = entry.record.component;
    if (!comp) return;
    if (resolvedComponents.has(entry.record)) return;
    if (isLazyComponent(comp)) {
      const loaded = await comp();
      const resolved = loaded && typeof loaded === 'object' && 'default' in loaded
        ? loaded.default
        : loaded;
      resolvedComponents.set(entry.record, markRaw(resolved));
    } else {
      resolvedComponents.set(entry.record, markRaw(comp));
    }
  }

  async function navigate(
    to: RouteLocationRaw,
    replace: boolean,
    fromHistory = false,
    redirectDepth = 0,
  ): Promise<void> {
    if (redirectDepth > 10) return;
    const token = ++navId;
    const { route: target, entry } = resolveInternal(to);
    const shouldReplace = replace || (typeof to === 'object' && Boolean(to.replace));

    // Follow route-level redirects before running global guards or loading components.
    const redirect = entry?.record.redirect;
    if (redirect !== undefined) {
      const rawNext = typeof redirect === 'function' ? redirect(target) : redirect;
      let nextTo: RouteLocationRaw = rawNext;
      if (typeof rawNext === 'string') {
        const parsed = parseUrl(rawNext);
        const mergedQuery = Object.keys(parsed.query).length > 0 ? parsed.query : target.query;
        const mergedHash = parsed.hash || target.hash;
        nextTo = `${parsed.path}${stringifyQuery(mergedQuery)}${mergedHash}`;
      } else if (rawNext && typeof rawNext === 'object') {
        nextTo = {
          ...rawNext,
          query: rawNext.query ?? target.query,
          hash: rawNext.hash ?? target.hash,
        };
      }
      return navigate(nextTo, shouldReplace, fromHistory, redirectDepth + 1);
    }

    const from = currentRoute.value;
    for (const guard of beforeGuards) {
      const result = await guard(target, from);
      if (token !== navId) return;
      if (result === false) return;
      if (result !== undefined && result !== true) {
        const nextReplace = shouldReplace || (typeof result === 'object' && Boolean(result.replace));
        return navigate(result, nextReplace, fromHistory, redirectDepth + 1);
      }
    }

    await resolveComponent(entry);
    if (token !== navId) return;

    const firstCommit = !started;
    started = true;
    const navState = typeof to === 'object' ? to.state : undefined;
    if (!fromHistory) {
      if (shouldReplace || firstCommit) history.replace(target.fullPath, navState);
      else if (target.fullPath !== from.fullPath) history.push(target.fullPath, navState);
      else if (navState) history.replace(target.fullPath, navState);
    }

    currentRoute.value = target;
    for (const hook of afterHooks) {
      hook(target, from);
    }
  }

  function ensureInitialNavigation(): Promise<void> {
    if (!initialNav) {
      const initialLocation = history.location || '/';
      initialNav = navigate(initialLocation, true, false);
    }
    return initialNav;
  }

  function ensureHistoryListener() {
    if (stopHistoryListen) return;
    stopHistoryListen = history.subscribe(() => {
      const loc = history.location || '/';
      if (loc === currentRoute.value.fullPath) return;
      void navigate(loc, true, true);
    });
  }

  const reactiveRoute = reactive({
    get name() { return currentRoute.value.name; },
    get path() { return currentRoute.value.path; },
    get fullPath() { return currentRoute.value.fullPath; },
    get params() { return currentRoute.value.params; },
    get query() { return currentRoute.value.query; },
    get hash() { return currentRoute.value.hash; },
    get matched() { return currentRoute.value.matched; },
    get meta() { return currentRoute.value.meta; },
  }) as unknown as RouteLocationNormalizedLoaded;

  const router: Router = {
    currentRoute,
    options,
    push(to: RouteLocationRaw) {
      const p = navigate(to, false, false);
      initialNav ??= p;
      return p;
    },
    replace(to: RouteLocationRaw) {
      const p = navigate(to, true, false);
      initialNav ??= p;
      return p;
    },
    back() {
      history.go(-1);
    },
    forward() {
      history.go(1);
    },
    go(delta: number) {
      history.go(delta);
    },
    beforeEach(guard: NavigationGuard) {
      beforeGuards.add(guard);
      return () => { beforeGuards.delete(guard); };
    },
    afterEach(hook: NavigationHookAfter) {
      afterHooks.add(hook);
      return () => { afterHooks.delete(hook); };
    },
    addRoute(route: RouteRecordRaw) {
      const entry = compileRoute(route);
      compiled.push(entry);
      return () => {
        const idx = compiled.indexOf(entry);
        if (idx >= 0) compiled.splice(idx, 1);
      };
    },
    removeRoute(name: RouteRecordName) {
      const idx = compiled.findIndex((entry) => entry.record.name === name);
      if (idx >= 0) compiled.splice(idx, 1);
    },
    hasRoute(name: RouteRecordName) {
      return compiled.some((entry) => entry.record.name === name);
    },
    getRoutes() {
      return compiled.map((entry) => entry.record);
    },
    resolve(to: RouteLocationRaw) {
      return resolveInternal(to).route;
    },
    isReady() {
      return ensureInitialNavigation();
    },
    install(app: App) {
      app.provide(ROUTER_KEY, router);
      app.provide(ROUTE_KEY, reactiveRoute);
      Object.defineProperty(app.config.globalProperties, '$router', {
        configurable: true,
        get: () => router,
      });
      Object.defineProperty(app.config.globalProperties, '$route', {
        configurable: true,
        get: () => currentRoute.value,
      });
      if (!app._context.components.RouterView) {
        app.component('RouterView', RouterView);
      }
      ensureHistoryListener();
      if (!started && !initialNav) {
        void ensureInitialNavigation();
      }
    },
  };

  // Expose component lookup on the router instance for RouterView.
  (router as Router & { __resolved?: WeakMap<RouteRecordRaw, Component> }).__resolved = resolvedComponents;
  return router;
}

export function useRouter(): Router {
  return inject(ROUTER_KEY)!;
}

export function useRoute(): RouteLocationNormalizedLoaded {
  return inject(ROUTE_KEY)!;
}

export const RouterView = defineComponent({
  name: 'RouterView',
  setup() {
    const router = inject(ROUTER_KEY) as (Router & { __resolved?: WeakMap<RouteRecordRaw, Component> }) | undefined;
    return () => {
      if (!router) return null;
      const record = router.currentRoute.value.matched[0];
      if (!record?.component) return null;
      const comp = router.__resolved?.get(record)
        ?? (isLazyComponent(record.component) ? null : record.component);
      return comp ? h(comp) : null;
    };
  },
});
