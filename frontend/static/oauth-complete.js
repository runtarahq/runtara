// The sign-in popup's last stop. runtara's OAuth callback, on the API's host, sends the popup
// here with the outcome in the query: `result=ok&connection=<id>`, `result=pending&connection=<id>`
// (signed in, waiting for a member to confirm it in the console) or `result=error&error=<code>`.
// This page is on the console's origin, so it can tell the console wherever the API is hosted:
// over a BroadcastChannel, which needs no link to the opener (an app's
// Cross-Origin-Opener-Policy can cut it), and over window.opener when that link survived. The
// console reads the connection from the API; the message only tells it to look. Nothing else is
// loaded here: no sign-in, no app.
(function () {
	var MESSAGES = {
		access_denied: 'Access was not given.',
		invalid_state: 'This sign-in expired or was already used. Try again.',
		invalid_request: 'The app’s answer was incomplete. Try again.',
		token_exchange_failed: 'The app did not let Runtara in.',
		browser_mismatch: 'Finish signing in in the browser you started in.'
	};

	var params = new URLSearchParams(window.location.search);
	var title = document.getElementById('title');
	var detail = document.getElementById('detail');
	var close = document.getElementById('close');
	function offerClose() {
		close.hidden = false;
		close.addEventListener('click', function () {
			window.close();
		});
	}

	// No outcome in the query: a reload, after the first visit removed it. Report nothing, or
	// whatever sign-in was running elsewhere would read it as a failure.
	if (!params.get('result')) {
		title.textContent = 'Signing in finished';
		detail.textContent = 'You can close this window.';
		offerClose();
		return;
	}

	var pending = params.get('result') === 'pending';
	var success = params.get('result') === 'ok' || pending;
	// The flow id the console wrote before opening this popup; the popup's sessionStorage
	// started as a copy of the console's.
	var flow = '';
	try {
		flow = window.sessionStorage.getItem('runtara-oauth-flow') || '';
	} catch (e) {
		// No sessionStorage: the message names no flow.
	}
	var message = {
		type: 'oauth-complete',
		flow: flow,
		success: success,
		pending: pending,
		connectionId: params.get('connection') || '',
		error: success ? '' : params.get('error') || 'server_error'
	};
	// Keep the outcome out of the history entry.
	window.history.replaceState(null, '', window.location.pathname);

	try {
		var channel = new BroadcastChannel('runtara-oauth');
		channel.postMessage(message);
		channel.close();
	} catch (e) {
		// No BroadcastChannel: the opener is the only way back.
	}
	if (window.opener) {
		try {
			window.opener.postMessage(message, window.location.origin);
		} catch (e) {
			// The opener is gone or on another origin; the channel covered it.
		}
	}

	if (pending) {
		title.textContent = 'Signed in';
		detail.textContent =
			'A member must confirm this connection in Runtara within 15 minutes. You can close this window.';
		offerClose();
	} else if (success) {
		title.textContent = 'Signed in';
		detail.textContent = 'You can close this window.';
		setTimeout(function () {
			window.close();
		}, 1000);
	} else {
		title.textContent = 'Signing in did not work';
		title.className = 'error';
		detail.textContent = MESSAGES[message.error] || 'Try again from Runtara.';
		offerClose();
	}
})();
