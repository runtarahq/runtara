// Live topics (13-api.md 3.2). A topic is <kind>:<scope>; a scope is <spaceId> or <spaceId>~<cutId>.
import type { Id, Scope } from '#lib/api/types.js';

export function scopeKey(scope: Scope): string {
	return scope.cut ? `${scope.spaceId}~${scope.cut}` : scope.spaceId;
}

export function parseScopeKey(key: string): Scope {
	const [spaceId, cut] = key.split('~');
	return cut ? { spaceId, cut } : { spaceId };
}

export const topics = {
	rollup: (scope: Scope) => `rollup:${scopeKey(scope)}`,
	contents: (scope: Scope) => `contents:${scopeKey(scope)}`,
	contentsDeep: (scope: Scope) => `contents-deep:${scopeKey(scope)}`,
	activity: (scope: Scope) => `activity:${scopeKey(scope)}`,
	run: (runId: Id) => `run:${runId}`,
	decisions: (who: 'me' | 'team' | 'all') => `decisions:${who}`,
	waitingCount: () => 'waiting-count',
	aiTool: () => 'onboarding:ai-tool',
	start: (startId: Id) => `start:${startId}`
};

export type TopicKind =
	| 'rollup'
	| 'contents'
	| 'contents-deep'
	| 'activity'
	| 'run'
	| 'decisions'
	| 'waiting-count'
	| 'onboarding'
	| 'start';

export function topicKind(topic: string): TopicKind {
	return topic.split(':')[0] as TopicKind;
}

export function topicArg(topic: string): string {
	return topic.slice(topic.indexOf(':') + 1);
}
