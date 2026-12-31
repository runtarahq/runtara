// A `LIMIT_EXCEEDED` refusal in words: which of the workspace's limits was hit, and its
// value. The server names the limit (`maxWorkflows`, `apiRequestsPerMinute`, ...).
import type { LimitRefusal } from '#lib/api/types.js';

/** What a count limit counts. */
const COUNTS: Record<string, string> = {
	maxWorkflows: 'workflows',
	maxApiKeys: 'API keys'
};

/** What a rate limit meters, and over what time. */
const RATES: Record<string, [what: string, per: string]> = {
	apiRequestsPerMinute: ['API requests', 'a minute'],
	compilationsPerHour: ['workflow builds', 'an hour'],
	workflowCallsPerMinute: ['workflow calls', 'a minute']
};

function tryAgain(seconds: number | undefined): string {
	return seconds !== undefined ? ` Try again in ${seconds} s.` : ' Try again shortly.';
}

/** The notice for a `LIMIT_EXCEEDED` refusal. */
export function limitNotice(r: Pick<LimitRefusal, 'limit' | 'maximum' | 'retryAfterSeconds'>): {
	title: string;
	text: string;
} {
	const max = r.maximum;
	const count = COUNTS[r.limit];
	if (count) {
		return {
			title: 'Limit reached',
			text: `This workspace has reached its limit of ${max} ${count}.`
		};
	}
	const rate = RATES[r.limit];
	if (rate) {
		return {
			title: `Too many ${rate[0]}`,
			text: `This workspace may make at most ${max} ${rate[0]} ${rate[1]}.${tryAgain(r.retryAfterSeconds)}`
		};
	}
	if (r.limit === 'maxConcurrentExecutions') {
		return {
			title: 'Too many runs at once',
			text: `This workspace may run at most ${max} workflows at the same time.${tryAgain(r.retryAfterSeconds)}`
		};
	}
	return {
		title: 'Limit reached',
		text: `This workspace has reached its ${r.limit} limit (${max}).`
	};
}
