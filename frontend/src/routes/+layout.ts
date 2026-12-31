// The UI is a static SPA: every page renders in the browser, and none is
// prerendered, so the host serves index.html (the adapter's fallback) for all routes.
export const ssr = false;
export const prerender = false;
