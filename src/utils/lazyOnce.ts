/**
 * Memoizes a dynamic module/factory import once it resolves, while clearing
 * the in-flight promise on rejection so a transient chunk failure never
 * permanently disables the feature for the rest of the session.
 */
export function createLazyLoader<T>(loader: () => Promise<T>) {
  let cached: T | null = null;
  let pending: Promise<T> | null = null;

  function load(): Promise<T> {
    if (cached !== null) return Promise.resolve(cached);
    pending ??= loader().then(
      (value) => {
        cached = value;
        return value;
      },
      (error) => {
        pending = null;
        throw error;
      },
    );
    return pending;
  }

  return {
    get value(): T | null {
      return cached;
    },
    load,
  };
}
