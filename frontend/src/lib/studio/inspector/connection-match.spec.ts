import { describe, expect, it } from 'vitest';
import type { ConnectionSummary, ConnectionType } from '#lib/api/types.js';
import { stepConnectionChoice, stepIntegrationIds } from './connection-match';

const conn = (id: string, app: string) => ({ id, title: id, app }) as ConnectionSummary;
const type = (integrationId: string, displayName: string) =>
	({ integrationId, displayName, formDefinition: {} }) as ConnectionType;

const all = [conn('exa-1', 'exa_api_key'), conn('thulium-1', 'Thulium'), conn('exa-2', 'Exa')];

describe('stepConnectionChoice', () => {
	it("offers only the step's app's connections, by integration id or name", () => {
		const choice = stepConnectionChoice(all, {
			integrationIds: ['exa_api_key'],
			types: [type('exa_api_key', 'Exa'), type('thulium_api_key', 'Thulium')]
		});
		expect(choice.filtered).toBe(true);
		expect(choice.connections.map((c) => c.id)).toEqual(['exa-1', 'exa-2']);
		expect(choice.connect).toEqual({ integrationId: 'exa_api_key', name: 'Exa' });
	});

	it("offers the action's own connection types, by name, over the app's", () => {
		const choice = stepConnectionChoice(all, {
			integrationIds: ['exa_api_key', 'thulium_api_key'],
			connectionTypes: [{ integrationId: 'thulium_api_key', displayName: 'Thulium' }]
		});
		expect(choice.connections.map((c) => c.id)).toEqual(['thulium-1']);
		expect(choice.connect).toEqual({ integrationId: 'thulium_api_key', name: 'Thulium' });
	});

	it('is empty, with something to connect, when the app has no connection yet', () => {
		const choice = stepConnectionChoice(all, {
			integrationIds: ['hubspot_token'],
			appName: 'HubSpot'
		});
		expect(choice.connections).toEqual([]);
		expect(choice.connect).toEqual({ integrationId: 'hubspot_token', name: 'HubSpot' });
	});

	it("offers every connection when the step's kinds aren't known", () => {
		const choice = stepConnectionChoice(all, {});
		expect(choice.filtered).toBe(false);
		expect(choice.connections).toHaveLength(3);
		expect(choice.connect).toBeNull();
	});
});

describe('stepIntegrationIds', () => {
	it("takes the action's connection types when it names them, else the app's ids, without repeats", () => {
		expect(stepIntegrationIds({ integrationIds: ['a', 'B', 'b'] })).toEqual(['a', 'B']);
		expect(
			stepIntegrationIds({
				integrationIds: ['a', 'b'],
				connectionTypes: [
					{ integrationId: 'c', displayName: 'C' },
					{ integrationId: 'C', displayName: 'C' }
				]
			})
		).toEqual(['c']);
	});
});
