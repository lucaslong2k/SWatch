import { signal } from '@preact/signals';
import { currentPage } from '../state/appStore.js';

export const ROUTE_TABLE = {
  overview: { path: '/', aliases: ['/overview'], roles: null },
  live: { path: '/live', aliases: [], roles: null },
  timeline: { path: '/timeline', aliases: [], roles: null },
  events: { path: '/events', aliases: [], roles: null },
  cameras: { path: '/cameras', aliases: [], roles: null },
  recordings: { path: '/recordings', aliases: [], roles: null },
  storage: { path: '/storage', aliases: [], roles: null },
  health: { path: '/health', aliases: [], roles: null },
  plugins: { path: '/plugins', aliases: [], roles: ['admin'] },
  notifications: { path: '/notifications', aliases: [], roles: ['admin', 'operator'] },
  settings: { path: '/settings', aliases: [], roles: ['admin'] },
};

const SHARE_PATH_RE = /^\/s\/([A-Za-z0-9_-]+)\/?$/;

function readQueryMap(search = typeof window !== 'undefined' ? window.location.search : '') {
  const params = new URLSearchParams(search || '');
  const out = {};
  for (const [k, v] of params.entries()) {
    out[k] = v;
  }
  return out;
}

export const routeQuery = signal(readQueryMap());

export function pathForPage(pageId) {
  return ROUTE_TABLE[pageId]?.path || '/';
}

export function parseLocation(
  pathname = typeof window !== 'undefined' ? window.location.pathname : '/',
  search = typeof window !== 'undefined' ? window.location.search : '',
) {
  const query = readQueryMap(search);
  const shareMatch = (pathname || '/').match(SHARE_PATH_RE);
  if (shareMatch) {
    return {
      page: 'public_share',
      shareToken: shareMatch[1],
      isKnown: true,
      allowedRoles: null,
      canonicalPath: pathname,
      query,
    };
  }

  const raw = pathname || '/';
  const cleanPath = raw.length > 1 ? raw.replace(/\/+$/, '') : '/';

  for (const [page, def] of Object.entries(ROUTE_TABLE)) {
    if (def.path === cleanPath || def.aliases.includes(cleanPath)) {
      return {
        page,
        shareToken: null,
        isKnown: true,
        allowedRoles: def.roles,
        canonicalPath: def.path,
        query,
      };
    }
  }

  return {
    page: 'overview',
    shareToken: null,
    isKnown: false,
    allowedRoles: null,
    canonicalPath: '/',
    query,
  };
}

export function initInitialRouteState() {
  if (typeof window === 'undefined') return;
  const parsed = parseLocation(window.location.pathname, window.location.search);
  if (parsed.isKnown && parsed.page !== 'public_share') {
    currentPage.value = parsed.page;
  }
  routeQuery.value = parsed.query;
}

export function syncRouteWithLocation({ role = null, onRedirectNotice = null } = {}) {
  if (typeof window === 'undefined') {
    return parseLocation('/', '');
  }
  const parsed = parseLocation(window.location.pathname, window.location.search);
  if (parsed.page === 'public_share') {
    routeQuery.value = parsed.query;
    return parsed;
  }
  if (!parsed.isKnown) {
    window.history.replaceState(null, '', '/');
    currentPage.value = 'overview';
    routeQuery.value = {};
    onRedirectNotice?.('routeNotFoundRedirect');
    return parseLocation('/', '');
  }
  if (parsed.allowedRoles && (!role || !parsed.allowedRoles.includes(role))) {
    window.history.replaceState(null, '', '/');
    currentPage.value = 'overview';
    routeQuery.value = {};
    onRedirectNotice?.('routeForbiddenRedirect');
    return parseLocation('/', '');
  }
  currentPage.value = parsed.page;
  routeQuery.value = parsed.query;
  return parsed;
}

export function navigate(targetPathOrPage, { query = null, replace = false } = {}) {
  if (typeof window === 'undefined') return;
  const baseHref =
    typeof targetPathOrPage === 'string' && targetPathOrPage.startsWith('/')
      ? targetPathOrPage
      : pathForPage(targetPathOrPage);
  const url = new URL(baseHref, window.location.origin);

  if (query && typeof query === 'object') {
    for (const [k, v] of Object.entries(query)) {
      if (v === null || v === undefined || v === '') {
        url.searchParams.delete(k);
      } else {
        url.searchParams.set(k, String(v));
      }
    }
  }

  const nextRel = `${url.pathname}${url.search}`;
  const curRel = `${window.location.pathname}${window.location.search}`;
  if (nextRel !== curRel) {
    window.history[replace ? 'replaceState' : 'pushState'](null, '', nextRel);
  }

  const parsed = parseLocation(url.pathname, url.search);
  if (parsed.page !== 'public_share') {
    currentPage.value = parsed.page;
  }
  routeQuery.value = parsed.query;
}

export function replaceRouteQuery(patch) {
  if (typeof window === 'undefined') return;
  const params = new URLSearchParams(window.location.search);
  for (const [k, v] of Object.entries(patch || {})) {
    if (v === null || v === undefined || v === '') {
      params.delete(k);
    } else {
      params.set(k, String(v));
    }
  }
  const qs = params.toString();
  const nextRel = `${window.location.pathname}${qs ? `?${qs}` : ''}`;
  const curRel = `${window.location.pathname}${window.location.search}`;
  if (nextRel !== curRel) {
    window.history.replaceState(null, '', nextRel);
  }
  routeQuery.value = readQueryMap(qs ? `?${qs}` : '');
}

export function handleLinkClick(e, href, onAfterNavigate) {
  if (
    e.defaultPrevented ||
    e.button !== 0 ||
    e.metaKey ||
    e.ctrlKey ||
    e.shiftKey ||
    e.altKey
  ) {
    return;
  }
  e.preventDefault();
  navigate(href);
  onAfterNavigate?.();
}
