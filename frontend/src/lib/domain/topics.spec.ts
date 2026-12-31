import { describe, expect, it } from 'vitest';
import { parseScopeKey, scopeKey, topicArg, topicKind, topics } from './topics';

describe('live topics and scope keys', () => {
	it('round-trips workspace and cut scope keys', () => {
		expect(scopeKey({ spaceId: 'sp_fin' })).toBe('sp_fin');
		expect(scopeKey({ spaceId: 'sp_fin', cut: 'sp_emea' })).toBe('sp_fin~sp_emea');

		expect(parseScopeKey('sp_fin')).toEqual({ spaceId: 'sp_fin' });
		expect(parseScopeKey('sp_fin~sp_emea')).toEqual({ spaceId: 'sp_fin', cut: 'sp_emea' });
	});

	it('builds canonical topic strings for workspace, cut, decisions, start, waitingCount, and aiTool', () => {
		const ws = { spaceId: 'sp_fin' };
		const cut = { spaceId: 'sp_fin', cut: 'sp_dach' };

		expect(topics.rollup(ws)).toBe('rollup:sp_fin');
		expect(topics.rollup(cut)).toBe('rollup:sp_fin~sp_dach');
		expect(topics.contents(ws)).toBe('contents:sp_fin');
		expect(topics.contents(cut)).toBe('contents:sp_fin~sp_dach');
		expect(topics.contentsDeep(ws)).toBe('contents-deep:sp_fin');
		expect(topics.contentsDeep(cut)).toBe('contents-deep:sp_fin~sp_dach');
		expect(topics.activity(ws)).toBe('activity:sp_fin');
		expect(topics.activity(cut)).toBe('activity:sp_fin~sp_dach');

		expect(topics.run('run_42')).toBe('run:run_42');
		expect(topics.decisions('me')).toBe('decisions:me');
		expect(topics.decisions('team')).toBe('decisions:team');
		expect(topics.decisions('all')).toBe('decisions:all');
		expect(topics.waitingCount()).toBe('waiting-count');
		expect(topics.aiTool()).toBe('onboarding:ai-tool');
		expect(topics.start('st_1')).toBe('start:st_1');
	});

	it('parses topicKind and topicArg across topic formats', () => {
		expect(topicKind('rollup:sp_fin~sp_dach')).toBe('rollup');
		expect(topicArg('rollup:sp_fin~sp_dach')).toBe('sp_fin~sp_dach');

		expect(topicKind('contents-deep:sp_top')).toBe('contents-deep');
		expect(topicArg('contents-deep:sp_top')).toBe('sp_top');

		expect(topicKind('decisions:me')).toBe('decisions');
		expect(topicArg('decisions:me')).toBe('me');
		expect(topicKind('decisions:all')).toBe('decisions');
		expect(topicArg('decisions:all')).toBe('all');

		expect(topicKind('start:st_1')).toBe('start');
		expect(topicArg('start:st_1')).toBe('st_1');

		expect(topicKind('onboarding:ai-tool')).toBe('onboarding');
		expect(topicArg('onboarding:ai-tool')).toBe('ai-tool');

		expect(topicKind('waiting-count')).toBe('waiting-count');
		expect(topicArg('waiting-count')).toBe('waiting-count');
	});
});
