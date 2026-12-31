/**
 * Legacy `/ui` and `/ui/<path>` bookmarks redirect to the root console routes,
 * preserving query string and hash while stripping leading slashes to avoid
 * protocol-relative redirects.
 */
export function legacyUiRedirectTarget(rest: string | undefined, url: URL): string {
	const cleaned = (rest ?? '').replace(/^\/+/, '');
	return `/${cleaned}${url.search}${url.hash}`;
}
