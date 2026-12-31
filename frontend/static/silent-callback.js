// The message oidc-client-ts waits for from its silent sign-in frame.
window.parent.postMessage(
	{ source: 'oidc-client', url: window.location.href, keepOpen: false },
	window.location.origin
);
