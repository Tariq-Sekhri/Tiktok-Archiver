// View state lives in the query string so a reload (or a copied browser
// preview link) reopens the same page, search, filters, and sort order.
// Default values are omitted to keep URLs short.

export type UrlValues = Record<string, string | null | undefined>;

export function readUrlParams() {
  return new URLSearchParams(window.location.search);
}

export function writeUrlParams(
  values: UrlValues,
  { push = false, reset = false }: { push?: boolean; reset?: boolean } = {},
) {
  const params = reset ? new URLSearchParams() : readUrlParams();
  for (const [key, value] of Object.entries(values)) {
    if (value) params.set(key, value);
    else params.delete(key);
  }
  const query = params.toString();
  const { pathname, search, hash } = window.location;
  const next = `${pathname}${query ? `?${query}` : ""}${hash}`;
  if (next === `${pathname}${search}${hash}`) return;
  if (push) window.history.pushState(null, "", next);
  else window.history.replaceState(window.history.state, "", next);
}

export function pick<T extends string>(value: string | null, allowed: readonly T[], fallback: T): T {
  return allowed.find((option) => option === value) ?? fallback;
}
