import {
  defineComponent,
  h,
  inject,
  ref,
  type App,
  type InjectionKey,
  type Ref,
  type VNodeChild,
} from 'vue';

export type LocaleMessageValue = string | { [key: string]: LocaleMessageValue };
export type LocaleMessageDictionary = Record<string, LocaleMessageValue>;
export type IntlDateTimeFormats = Record<string, Record<string, Intl.DateTimeFormatOptions>>;
export type IntlNumberFormats = Record<string, Record<string, Intl.NumberFormatOptions>>;

export interface I18nOptions {
  legacy?: boolean;
  globalInjection?: boolean;
  locale?: string;
  fallbackLocale?: string;
  messages?: Record<string, LocaleMessageDictionary | undefined>;
  datetimeFormats?: IntlDateTimeFormats;
  numberFormats?: IntlNumberFormats;
  fallbackWarn?: boolean;
  missingWarn?: boolean;
  missing?: (locale: string, key: string) => void;
}

export interface TranslateFn {
  (key: string): string;
  (key: string, plural: number): string;
  (key: string, named: Record<string, unknown>, plural?: number): string;
}

export interface Composer {
  locale: Ref<string>;
  t: TranslateFn;
  te: (key: string, locale?: string) => boolean;
  d: (value: Date | number | string, formatKey?: string) => string;
  n: (value: number, formatKey?: string) => string;
  mergeLocaleMessage: (locale: string, message: LocaleMessageDictionary) => void;
  setLocaleMessage: (locale: string, message: LocaleMessageDictionary) => void;
  setMissingHandler: (handler: ((locale: string, key: string) => void) | null) => void;
}

export interface I18nInstance {
  global: Composer;
  install(app: App): void;
}

const I18N_KEY: InjectionKey<Composer> = Symbol('satchel-i18n');
let latestComposer: Composer | null = null;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function mergeInto(target: Record<string, LocaleMessageValue>, source: LocaleMessageDictionary): void {
  for (const [key, value] of Object.entries(source)) {
    const existing = target[key];
    if (isRecord(value) && isRecord(existing)) {
      mergeInto(existing as Record<string, LocaleMessageValue>, value as LocaleMessageDictionary);
    } else if (isRecord(value)) {
      const clone: Record<string, LocaleMessageValue> = {};
      mergeInto(clone, value as LocaleMessageDictionary);
      target[key] = clone;
    } else {
      target[key] = value;
    }
  }
}

function lookupMessage(root: LocaleMessageDictionary | undefined, key: string): string | undefined {
  if (!root) return undefined;
  const direct = root[key];
  if (typeof direct === 'string') return direct;
  let current: unknown = root;
  for (const segment of key.split('.')) {
    if (!isRecord(current)) return undefined;
    current = current[segment];
  }
  return typeof current === 'string' ? current : undefined;
}

function selectPlural(template: string, plural?: number): string {
  if (plural === undefined || !template.includes('|')) return template;
  const forms = template.split('|').map((part) => part.trim());
  if (forms.length <= 1) return template;
  const abs = Math.abs(plural);
  if (forms.length === 2) return (abs === 1 ? forms[0] : forms[1]) ?? template;
  if (plural === 0) return forms[0] ?? template;
  if (abs === 1) return forms[1] ?? template;
  return forms[2] ?? forms[forms.length - 1] ?? template;
}

const TOKEN_RE = /\{'([^']*)'\}|\{(\w+)\}/g;

function interpolate(template: string, named?: Record<string, unknown>): string {
  if (!template.includes('{')) return template;
  return template.replace(TOKEN_RE, (match, literal: string | undefined, name: string | undefined) => {
    if (literal !== undefined) return literal;
    if (name !== undefined && named && Object.prototype.hasOwnProperty.call(named, name)) {
      const value = named[name];
      return value === undefined || value === null ? '' : String(value);
    }
    return match;
  });
}

function parseArgs(
  arg1?: Record<string, unknown> | number,
  arg2?: number,
): { named?: Record<string, unknown>; plural?: number } {
  if (typeof arg1 === 'number') {
    return { named: { count: arg1, n: arg1 }, plural: arg1 };
  }
  if (arg1 && typeof arg2 === 'number') {
    return { named: { count: arg2, n: arg2, ...arg1 }, plural: arg2 };
  }
  if (arg1) {
    const plural = typeof arg1.count === 'number'
      ? arg1.count
      : typeof arg1.n === 'number'
        ? arg1.n
        : undefined;
    return { named: arg1, plural };
  }
  return {};
}

const I18nT = defineComponent({
  name: 'i18n-t',
  props: {
    keypath: { type: String, required: true },
    tag: { type: String, default: '' },
    plural: { type: Number, default: undefined },
  },
  setup(props, { slots, attrs }) {
    const composer = useI18n();
    return () => {
      const raw = props.plural !== undefined ? composer.t(props.keypath, props.plural) : composer.t(props.keypath);
      const children: VNodeChild[] = [];
      let lastIndex = 0;
      for (const match of raw.matchAll(/\{(\w+)\}/g)) {
        const index = match.index ?? 0;
        if (index > lastIndex) children.push(raw.slice(lastIndex, index));
        const slot = slots[match[1]!];
        if (slot) children.push(...slot());
        else children.push(match[0]);
        lastIndex = index + match[0].length;
      }
      if (lastIndex < raw.length) children.push(raw.slice(lastIndex));
      return props.tag ? h(props.tag, attrs, children) : children;
    };
  },
});

export function createI18n(options: I18nOptions = {}): I18nInstance {
  const locale = ref<string>(options.locale ?? 'en');
  const fallbackLocale = options.fallbackLocale;
  const catalogues = new Map<string, Record<string, LocaleMessageValue>>();
  const version = ref(0);
  let missingHandler: ((loc: string, key: string) => void) | null = options.missing ?? null;

  if (options.messages) {
    for (const [loc, dict] of Object.entries(options.messages)) {
      if (!dict) continue;
      const target: Record<string, LocaleMessageValue> = {};
      mergeInto(target, dict);
      catalogues.set(loc, target);
    }
  }

  const dateFormatters = new Map<string, Intl.DateTimeFormat>();
  const numberFormatters = new Map<string, Intl.NumberFormat>();

  function resolve(key: string, loc: string): string | undefined {
    void version.value;
    return lookupMessage(catalogues.get(loc), key);
  }

  const t: TranslateFn = (
    key: string,
    arg1?: Record<string, unknown> | number,
    arg2?: number,
  ): string => {
    const activeLocale = locale.value;
    let template = resolve(key, activeLocale);
    if (template === undefined) {
      missingHandler?.(activeLocale, key);
      if (fallbackLocale && fallbackLocale !== activeLocale) {
        template = resolve(key, fallbackLocale);
      }
    }
    if (template === undefined) return key;
    const { named, plural } = parseArgs(arg1, arg2);
    return interpolate(selectPlural(template, plural), named);
  };

  function te(key: string, loc?: string): boolean {
    const targetLocale = loc ?? locale.value;
    return resolve(key, targetLocale) !== undefined;
  }

  function d(value: Date | number | string, formatKey?: string): string {
    const activeLocale = locale.value;
    const cacheKey = `${activeLocale}\u0000${formatKey ?? ''}`;
    let formatter = dateFormatters.get(cacheKey);
    if (!formatter) {
      const opts = formatKey ? options.datetimeFormats?.[activeLocale]?.[formatKey] : undefined;
      formatter = new Intl.DateTimeFormat(activeLocale, opts);
      dateFormatters.set(cacheKey, formatter);
    }
    const date = value instanceof Date ? value : new Date(value);
    return formatter.format(date);
  }

  function n(value: number, formatKey?: string): string {
    const activeLocale = locale.value;
    const cacheKey = `${activeLocale}\u0000${formatKey ?? ''}`;
    let formatter = numberFormatters.get(cacheKey);
    if (!formatter) {
      const opts = formatKey ? options.numberFormats?.[activeLocale]?.[formatKey] : undefined;
      formatter = new Intl.NumberFormat(activeLocale, opts);
      numberFormatters.set(cacheKey, formatter);
    }
    return formatter.format(value);
  }

  function mergeLocaleMessage(loc: string, message: LocaleMessageDictionary): void {
    let target = catalogues.get(loc);
    if (!target) {
      target = {};
      catalogues.set(loc, target);
    }
    mergeInto(target, message);
    version.value += 1;
  }

  function setLocaleMessage(loc: string, message: LocaleMessageDictionary): void {
    const target: Record<string, LocaleMessageValue> = {};
    mergeInto(target, message);
    catalogues.set(loc, target);
    version.value += 1;
  }

  function setMissingHandler(handler: ((loc: string, key: string) => void) | null): void {
    missingHandler = handler;
  }

  const global: Composer = {
    locale,
    t,
    te,
    d,
    n,
    mergeLocaleMessage,
    setLocaleMessage,
    setMissingHandler,
  };
  latestComposer = global;

  return {
    global,
    install(app: App) {
      app.provide(I18N_KEY, global);
      if (!app._context.components['i18n-t']) app.component('i18n-t', I18nT);
      if (!app._context.components.I18nT) app.component('I18nT', I18nT);
      if (options.globalInjection !== false) {
        app.config.globalProperties.$t = t;
        app.config.globalProperties.$te = te;
        app.config.globalProperties.$d = d;
        app.config.globalProperties.$n = n;
        app.config.globalProperties.$i18n = global;
      }
    },
  };
}

export function useI18n(): Composer {
  const injected = inject(I18N_KEY, null);
  if (injected) return injected;
  if (latestComposer) return latestComposer;
  return createI18n({ locale: 'en', messages: {} }).global;
}

declare module 'vue' {
  interface ComponentCustomProperties {
    $t: TranslateFn;
    $te: (key: string, locale?: string) => boolean;
    $d: (value: Date | number | string, formatKey?: string) => string;
    $n: (value: number, formatKey?: string) => string;
    $i18n: Composer;
  }

  interface GlobalComponents {
    'i18n-t': typeof I18nT;
    I18nT: typeof I18nT;
  }
}
