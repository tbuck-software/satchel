import type { IntlDateTimeFormats, IntlNumberFormats } from 'vue-i18n';

const SHARED_DATETIME_FORMATS: Record<string, Intl.DateTimeFormatOptions> = {
  time: { hour: '2-digit', minute: '2-digit', hour12: false },
  weekday: { weekday: 'short' },
  date: { day: 'numeric', month: 'short' },
  dateWithYear: { day: 'numeric', month: 'short', year: 'numeric' },
  dateTime: { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit', hour12: false },
  long: { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric' },
};

const SHARED_NUMBER_FORMATS: Record<string, Intl.NumberFormatOptions> = {
  integer: { maximumFractionDigits: 0 },
  decimal: { minimumFractionDigits: 1, maximumFractionDigits: 1 },
  percent: { style: 'percent', maximumFractionDigits: 0 },
};

/**
 * Named formats for `d()` and `n()`. Every locale carries the same names so a
 * call site never has to know which one is active.
 */
export const datetimeFormats: IntlDateTimeFormats = {
  en: SHARED_DATETIME_FORMATS,
  de: SHARED_DATETIME_FORMATS,
};

export const numberFormats: IntlNumberFormats = {
  en: SHARED_NUMBER_FORMATS,
  de: SHARED_NUMBER_FORMATS,
};
