/**
 * The `behavior` for a scripted scroll. An explicit `'smooth'` beats the
 * reduced-motion rule in base.css, so scripted scrolls ask here instead.
 */
export function scrollBehavior(): ScrollBehavior {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return 'auto';
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth';
}
