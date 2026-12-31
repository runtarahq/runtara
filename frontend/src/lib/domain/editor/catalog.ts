import type {
	ConditionExpr,
	ConnectionSummary,
	ExecutionStep,
	MappingValue,
	WorkflowSummary
} from '#lib/api/types.js';
import { duration } from '#lib/domain/format.js';
import { humanise } from '#lib/domain/decisions.js';

export type StepIconKey =
	| 'branch'
	| 'switch'
	| 'parallel'
	| 'loop'
	| 'clock'
	| 'person'
	| 'http'
	| 'table'
	| 'workflow'
	| 'transform'
	| 'state'
	| 'filter'
	| 'finish'
	| 'error'
	| 'helper'
	| 'step';

export type StepCategory = 'control' | 'app' | 'wait' | 'data' | 'helper' | 'terminal';

export interface FailurePolicyDefaults {
	canFail: boolean;
	maxRetries: number;
	retryDelayMs: number;
	timeoutMs: number | null;
}

export interface StepKindMeta {
	stepType: string;
	label: string;
	icon: StepIconKey;
	category: StepCategory;
	isHelper: boolean;
	isTerminal: boolean;
	defaultFailure: FailurePolicyDefaults;
}

export const HELPER_STEP_TYPES: ReadonlySet<string> = new Set([
	'CurrentTimestamp',
	'Timestamp',
	'FormatString',
	'TemplateString',
	'GenerateUuid',
	'Uuid',
	'ParseJson',
	'JsonParse',
	'ExtractField',
	'PickField',
	'Compute'
]);

const APP_FAILURE: FailurePolicyDefaults = {
	canFail: true,
	maxRetries: 3,
	retryDelayMs: 2000,
	timeoutMs: 30_000
};

const NO_RETRY_FAILURE: FailurePolicyDefaults = {
	canFail: true,
	maxRetries: 0,
	retryDelayMs: 0,
	timeoutMs: null
};

const NON_FAILING: FailurePolicyDefaults = {
	canFail: false,
	maxRetries: 0,
	retryDelayMs: 0,
	timeoutMs: null
};

export const DEFAULT_FAILURE_POLICY: Record<string, FailurePolicyDefaults> = {
	Http: APP_FAILURE,
	Slack: APP_FAILURE,
	Gmail: APP_FAILURE,
	Table: APP_FAILURE,
	Query: APP_FAILURE,
	Webhook: APP_FAILURE,
	Split: NO_RETRY_FAILURE,
	While: NO_RETRY_FAILURE,
	Parallel: NO_RETRY_FAILURE,
	EmbedWorkflow: NO_RETRY_FAILURE,
	Workflow: NO_RETRY_FAILURE,
	Delay: NO_RETRY_FAILURE,
	WaitForSignal: NO_RETRY_FAILURE,
	HumanInput: NO_RETRY_FAILURE,
	WaitForInstances: NO_RETRY_FAILURE,
	Condition: NON_FAILING,
	Conditional: NON_FAILING,
	Switch: NON_FAILING,
	Filter: NON_FAILING,
	Transform: NON_FAILING,
	SetState: NON_FAILING,
	GetState: NON_FAILING,
	Finish: NON_FAILING,
	Error: NON_FAILING
};

export interface ConnectionActionDef {
	action: string;
	label: string;
	stepType: string;
	description?: string;
}

export const CONNECTION_ACTION_CATALOG: Record<string, ConnectionActionDef[]> = {
	slack_bot: [
		{ action: 'post_message', label: 'Send a Slack message', stepType: 'Slack' },
		{ action: 'update_message', label: 'Update a Slack message', stepType: 'Slack' }
	],
	Slack: [
		{ action: 'post_message', label: 'Send a Slack message', stepType: 'Slack' },
		{ action: 'update_message', label: 'Update a Slack message', stepType: 'Slack' }
	],
	Gmail: [{ action: 'send_email', label: 'Send an email', stepType: 'Gmail' }],
	shopify_access_token: [
		{ action: 'get_order', label: 'Read an order in Shopify', stepType: 'Http' },
		{ action: 'update_inventory', label: 'Update stock in Shopify', stepType: 'Http' }
	],
	Shopify: [
		{ action: 'get_order', label: 'Read an order in Shopify', stepType: 'Http' },
		{ action: 'update_inventory', label: 'Update stock in Shopify', stepType: 'Http' }
	],
	stripe_api_key: [
		{ action: 'refund', label: 'Issue a Stripe refund', stepType: 'Http' },
		{ action: 'list_overdue', label: 'List overdue invoices', stepType: 'Http' }
	],
	Stripe: [
		{ action: 'refund', label: 'Issue a Stripe refund', stepType: 'Http' },
		{ action: 'list_overdue', label: 'List overdue invoices', stepType: 'Http' }
	],
	hubspot_private_app: [
		{ action: 'upsert_contact', label: 'Save contact in HubSpot', stepType: 'Http' }
	],
	HubSpot: [{ action: 'upsert_contact', label: 'Save contact in HubSpot', stepType: 'Http' }],
	zendesk_api_token: [
		{ action: 'create_ticket', label: 'Create a Zendesk ticket', stepType: 'Http' }
	],
	Zendesk: [{ action: 'create_ticket', label: 'Create a Zendesk ticket', stepType: 'Http' }],
	dhl_api_key: [{ action: 'create_shipment', label: 'Create a DHL shipment', stepType: 'Http' }],
	DHL: [{ action: 'create_shipment', label: 'Create a DHL shipment', stepType: 'Http' }],
	http_bearer: [{ action: 'request', label: 'Send an HTTP request', stepType: 'Http' }],
	'Supplier API': [{ action: 'create_order', label: 'Order from supplier', stepType: 'Http' }],
	Salesforce: [
		{ action: 'get_deal', label: 'Read a Salesforce deal', stepType: 'Http' },
		{ action: 'update_deal', label: 'Update a Salesforce deal', stepType: 'Http' }
	],
	Commerzbank: [{ action: 'transfer', label: 'Schedule a bank transfer', stepType: 'Http' }],
	DATEV: [{ action: 'book_entry', label: 'Record a booking in DATEV', stepType: 'Http' }],
	google_ads_oauth: [
		{ action: 'pause_keyword', label: 'Pause keyword in Google Ads', stepType: 'Http' }
	],
	'Google Ads': [
		{ action: 'pause_keyword', label: 'Pause keyword in Google Ads', stepType: 'Http' }
	],
	Jira: [{ action: 'create_issue', label: 'Create a Jira issue', stepType: 'Http' }],
	GitHub: [{ action: 'create_issue', label: 'Create a GitHub issue', stepType: 'Http' }],
	DocuSign: [{ action: 'send_envelope', label: 'Send a DocuSign envelope', stepType: 'Http' }],
	Snowflake: [{ action: 'run_query', label: 'Query Snowflake', stepType: 'Http' }],
	Okta: [{ action: 'assign_user', label: 'Update access in Okta', stepType: 'Http' }],
	Personio: [{ action: 'get_employee', label: 'Look up person in Personio', stepType: 'Http' }]
};

export function isHelperStepType(stepType: string): boolean {
	return HELPER_STEP_TYPES.has(stepType);
}

export function getDefaultFailurePolicy(stepType: string): FailurePolicyDefaults {
	if (HELPER_STEP_TYPES.has(stepType)) return NON_FAILING;
	return DEFAULT_FAILURE_POLICY[stepType] ?? NO_RETRY_FAILURE;
}

export function getStepKindMeta(
	step: Pick<
		ExecutionStep,
		'stepType' | 'cases' | 'defaultCase' | 'responseSchema' | 'actionKey' | 'label'
	>
): StepKindMeta {
	const t = step.stepType;
	const defaultFailure = getDefaultFailurePolicy(t);
	if (HELPER_STEP_TYPES.has(t)) {
		return {
			stepType: t,
			label: helperLabel(t),
			icon: 'helper',
			category: 'helper',
			isHelper: true,
			isTerminal: false,
			defaultFailure
		};
	}

	switch (t) {
		case 'Condition':
		case 'Conditional':
			return {
				stepType: t,
				label: 'Yes / no',
				icon: 'branch',
				category: 'control',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'Switch': {
			const hasRoutes =
				Boolean(step.defaultCase) || Boolean(step.cases?.some((c) => Boolean(c.next)));
			return {
				stepType: t,
				label: hasRoutes ? 'Route by value' : 'Pick a value',
				icon: 'switch',
				category: 'control',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		}
		case 'Parallel':
			return {
				stepType: t,
				label: 'At the same time',
				icon: 'parallel',
				category: 'control',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'Split':
			return {
				stepType: t,
				label: 'For each',
				icon: 'loop',
				category: 'control',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'While':
			return {
				stepType: t,
				label: 'Repeat while',
				icon: 'loop',
				category: 'control',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'Delay':
			return {
				stepType: t,
				label: 'Wait for a while',
				icon: 'clock',
				category: 'wait',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'WaitForSignal':
		case 'HumanInput': {
			const isPerson = Boolean(step.responseSchema || step.actionKey || step.label);
			return {
				stepType: t,
				label: isPerson ? 'Ask a person' : 'Wait for a signal',
				icon: isPerson ? 'person' : 'clock',
				category: 'wait',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		}
		case 'WaitForInstances':
			return {
				stepType: t,
				label: 'Wait for runs it started',
				icon: 'clock',
				category: 'wait',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'Http':
		case 'Webhook':
			return {
				stepType: t,
				label: 'HTTP request',
				icon: 'http',
				category: 'app',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'Slack':
			return {
				stepType: t,
				label: 'Send a Slack message',
				icon: 'http',
				category: 'app',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'Gmail':
			return {
				stepType: t,
				label: 'Send an email',
				icon: 'http',
				category: 'app',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'Table':
		case 'Query':
			return {
				stepType: t,
				label: 'Use a table',
				icon: 'table',
				category: 'data',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'EmbedWorkflow':
		case 'Workflow':
			return {
				stepType: t,
				label: 'Run another workflow',
				icon: 'workflow',
				category: 'control',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'Filter':
			return {
				stepType: t,
				label: 'Filter items',
				icon: 'filter',
				category: 'data',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'Transform':
			return {
				stepType: t,
				label: 'Shape data',
				icon: 'transform',
				category: 'data',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'SetState':
		case 'GetState':
			return {
				stepType: t,
				label: t === 'SetState' ? 'Save value' : 'Read saved value',
				icon: 'state',
				category: 'data',
				isHelper: false,
				isTerminal: false,
				defaultFailure
			};
		case 'Finish':
			return {
				stepType: t,
				label: 'Done',
				icon: 'finish',
				category: 'terminal',
				isHelper: false,
				isTerminal: true,
				defaultFailure
			};
		case 'Error':
			return {
				stepType: t,
				label: 'Stop with an error',
				icon: 'error',
				category: 'terminal',
				isHelper: false,
				isTerminal: true,
				defaultFailure
			};
		default:
			return {
				stepType: t,
				label: humanise(t),
				icon: 'step',
				category: 'app',
				isHelper: false,
				isTerminal: false,
				defaultFailure: { canFail: true, maxRetries: 0, retryDelayMs: 0, timeoutMs: null }
			};
	}
}

function helperLabel(t: string): string {
	switch (t) {
		case 'CurrentTimestamp':
		case 'Timestamp':
			return 'Current timestamp';
		case 'FormatString':
		case 'TemplateString':
			return 'Format text';
		case 'GenerateUuid':
		case 'Uuid':
			return 'Generate ID';
		case 'ParseJson':
		case 'JsonParse':
			return 'Read JSON';
		case 'ExtractField':
		case 'PickField':
			return 'Pick field';
		case 'Compute':
			return 'Calculate value';
		default:
			return humanise(t);
	}
}

export interface SummaryContext {
	connections?: ConnectionSummary[];
	workflows?: (WorkflowSummary & { version?: number })[];
	workflowVersions?: Record<string, number>;
	stepNames?: Record<string, string>;
}

export function formatFailurePolicyWords(step: ExecutionStep): string | null {
	const def = getDefaultFailurePolicy(step.stepType);
	if (!def.canFail) return null;
	if (step.maxRetries === undefined) return null;
	if (step.maxRetries === def.maxRetries) return null;
	if (step.maxRetries === 0) return 'no retries';
	if (step.maxRetries === 1) return 'retries once';
	return `${step.maxRetries} retries`;
}

export function formatMappingValueWords(
	v?: MappingValue | string | number,
	stepNames?: Record<string, string>
): string {
	if (v === undefined || v === null) return '';
	if (typeof v === 'string' || typeof v === 'number') return String(v);
	switch (v.type) {
		case 'reference': {
			const prefix =
				!v.stepId || v.stepId === '__input' || v.stepId === 'input'
					? 'Workflow input'
					: v.stepId === '__loop' || v.stepId === 'loop'
						? 'This item'
						: v.stepId === '__error'
							? 'Error'
							: (stepNames?.[v.stepId] ?? v.stepId);
			return v.path ? `${prefix} › ${v.path}` : prefix;
		}
		case 'immediate': {
			if (v.value === null || v.value === undefined) return 'empty';
			if (typeof v.value === 'string') return v.value;
			if (typeof v.value === 'number' || typeof v.value === 'boolean') return String(v.value);
			if (Array.isArray(v.value)) return `${v.value.length} items`;
			return 'value';
		}
		case 'template':
			return v.template.length > 40 ? `${v.template.slice(0, 37)}…` : v.template;
		case 'composite': {
			const keys = Object.keys(v.fields ?? {});
			if (keys.length > 0) return keys.join(', ');
			if (v.items) return `${v.items.length} items`;
			return 'values';
		}
	}
}

const OP_WORDS: Record<string, string> = {
	eq: 'is',
	neq: 'is not',
	gt: '>',
	gte: '≥',
	lt: '<',
	lte: '≤',
	contains: 'contains',
	exists: 'exists',
	in: 'is one of'
};

export function formatConditionSummary(
	expr?: ConditionExpr,
	stepNames?: Record<string, string>
): string {
	if (!expr || !expr.rules || expr.rules.length === 0) return 'no condition set';
	const first = expr.rules[0];
	if (expr.rules.length === 1 && !('logic' in first)) {
		const left =
			first.fact?.type === 'reference'
				? first.fact.path
				: formatMappingValueWords(first.fact, stepNames) || 'value';
		const op = OP_WORDS[first.op] ?? first.op;
		if (first.op === 'exists') return `${left} exists`;
		const right = formatMappingValueWords(first.value, stepNames);
		const prefix = expr.not ? 'not ' : '';
		return `${prefix}${left} ${op} ${right}`.trim();
	}
	return `${expr.rules.length} rules`;
}

export function formatStepSummary(step: ExecutionStep, ctx: SummaryContext = {}): string {
	const meta = getStepKindMeta(step);
	const parts: string[] = [];

	switch (step.stepType) {
		case 'Table':
		case 'Query': {
			parts.push(step.action ? humanise(step.action) : 'Query');
			break;
		}
		case 'Http':
		case 'Slack':
		case 'Gmail':
		case 'Webhook': {
			const conn = step.connectionId
				? ctx.connections?.find((c) => c.id === step.connectionId)
				: undefined;
			const act = step.action ? humanise(step.action) : '';
			if (conn && act) parts.push(`${conn.title} · ${act}`);
			else if (conn) parts.push(conn.title);
			else if (act) parts.push(act);
			else parts.push(meta.label);
			break;
		}
		case 'Split': {
			const over = formatMappingValueWords(step.items, ctx.stepNames);
			parts.push(over ? `each item of ${over}` : 'For each item');
			if (step.parallel) {
				const cap =
					typeof step.maxConcurrency === 'number' ? ` · up to ${step.maxConcurrency}` : '';
				parts.push(`at the same time${cap}`);
			}
			break;
		}
		case 'While': {
			parts.push(formatConditionSummary(step.condition, ctx.stepNames));
			if (typeof step.maxIterations === 'number') {
				parts.push(`at most ${step.maxIterations} times`);
			}
			break;
		}
		case 'Condition':
		case 'Conditional':
		case 'Filter': {
			parts.push(formatConditionSummary(step.condition, ctx.stepNames));
			break;
		}
		case 'Switch': {
			const count = step.cases?.length ?? 0;
			parts.push(
				count > 0 ? `${meta.label} · ${count} ${count === 1 ? 'case' : 'cases'}` : meta.label
			);
			break;
		}
		case 'Parallel': {
			const count = step.branches?.length ?? 0;
			parts.push(`${count} branches at once`);
			break;
		}
		case 'EmbedWorkflow':
		case 'Workflow': {
			const wf = step.workflowId ? ctx.workflows?.find((w) => w.id === step.workflowId) : undefined;
			const targetName = wf?.name ?? 'Another workflow';
			if (step.pinnedVersion) {
				const latestVer =
					(step.workflowId ? ctx.workflowVersions?.[step.workflowId] : undefined) ?? wf?.version;
				const newer =
					latestVer && latestVer > step.pinnedVersion ? ` · newer v${latestVer} exists` : '';
				parts.push(`${targetName} · v${step.pinnedVersion}${newer}`);
			} else {
				parts.push(`${targetName} · Latest published`);
			}
			break;
		}
		case 'Delay': {
			if (typeof step.durationMs === 'number') parts.push(`Wait ${duration(step.durationMs)}`);
			else if (step.until)
				parts.push(`Until ${formatMappingValueWords(step.until, ctx.stepNames)}`);
			else parts.push('Wait for a while');
			break;
		}
		case 'WaitForSignal':
		case 'HumanInput': {
			if (typeof step.label === 'string' && step.label.trim()) {
				parts.push(step.label.trim());
			} else {
				parts.push(meta.label);
			}
			break;
		}
		case 'WaitForInstances': {
			parts.push(step.waitForMode === 'any' ? 'Wait for any run' : 'Wait for all runs');
			break;
		}
		case 'Finish': {
			const keys = Object.keys(step.outputs ?? {});
			parts.push(keys.length > 0 ? `returns ${keys.join(', ')}` : 'returns nothing');
			break;
		}
		case 'Error': {
			parts.push(step.errorCode ? step.errorCode : 'Stops with an error');
			break;
		}
		default: {
			parts.push(meta.label);
		}
	}

	const retryNote = formatFailurePolicyWords(step);
	if (retryNote) parts.push(retryNote);
	return parts.join(' · ');
}

export interface PaletteItem {
	id: string;
	kind: 'step' | 'connection_action' | 'workflow';
	stepType: string;
	label: string;
	subtitle: string;
	icon: StepIconKey;
	category: StepCategory;
	connectionId?: string;
	workflowId?: string;
	action?: string;
}

const CORE_PALETTE_ITEMS: PaletteItem[] = [
	{
		id: 'step:Condition',
		kind: 'step',
		stepType: 'Condition',
		label: 'Yes / no',
		subtitle: 'Follow one of two paths',
		icon: 'branch',
		category: 'control'
	},
	{
		id: 'step:Switch',
		kind: 'step',
		stepType: 'Switch',
		label: 'Route by value',
		subtitle: 'Pick a path from cases',
		icon: 'switch',
		category: 'control'
	},
	{
		id: 'step:Parallel',
		kind: 'step',
		stepType: 'Parallel',
		label: 'At the same time',
		subtitle: 'Run branches together',
		icon: 'parallel',
		category: 'control'
	},
	{
		id: 'step:Split',
		kind: 'step',
		stepType: 'Split',
		label: 'For each',
		subtitle: 'Repeat for each item in a list',
		icon: 'loop',
		category: 'control'
	},
	{
		id: 'step:While',
		kind: 'step',
		stepType: 'While',
		label: 'Repeat while',
		subtitle: 'Repeat while a condition holds',
		icon: 'loop',
		category: 'control'
	},
	{
		id: 'step:WaitForSignal',
		kind: 'step',
		stepType: 'WaitForSignal',
		label: 'Ask a person',
		subtitle: 'Wait until someone answers',
		icon: 'person',
		category: 'wait'
	},
	{
		id: 'step:Delay',
		kind: 'step',
		stepType: 'Delay',
		label: 'Wait for a while',
		subtitle: 'Pause before continuing',
		icon: 'clock',
		category: 'wait'
	},
	{
		id: 'step:Http',
		kind: 'step',
		stepType: 'Http',
		label: 'HTTP request',
		subtitle: 'Call an external API',
		icon: 'http',
		category: 'app'
	},
	{
		id: 'step:Filter',
		kind: 'step',
		stepType: 'Filter',
		label: 'Filter items',
		subtitle: 'Keep items matching a rule',
		icon: 'filter',
		category: 'data'
	},
	{
		id: 'step:Transform',
		kind: 'step',
		stepType: 'Transform',
		label: 'Shape data',
		subtitle: 'Map or format values',
		icon: 'transform',
		category: 'data'
	},
	{
		id: 'step:Finish',
		kind: 'step',
		stepType: 'Finish',
		label: 'Done',
		subtitle: 'End this path and return values',
		icon: 'finish',
		category: 'terminal'
	},
	{
		id: 'step:Error',
		kind: 'step',
		stepType: 'Error',
		label: 'Stop with an error',
		subtitle: 'End this path with an error',
		icon: 'error',
		category: 'terminal'
	}
];

export function searchPaletteItems(
	query: string,
	connections: ConnectionSummary[] = [],
	workflows: WorkflowSummary[] = []
): PaletteItem[] {
	const items: PaletteItem[] = [...CORE_PALETTE_ITEMS];

	for (const conn of connections) {
		const actions = CONNECTION_ACTION_CATALOG[conn.app] ?? [
			{ action: 'request', label: `Use ${conn.title}`, stepType: 'Http' }
		];
		for (const act of actions) {
			items.push({
				id: `conn:${conn.id}:${act.action}`,
				kind: 'connection_action',
				stepType: act.stepType,
				label: act.label,
				subtitle: conn.title,
				icon: 'http',
				category: 'app',
				connectionId: conn.id,
				action: act.action
			});
		}
	}

	for (const wf of workflows) {
		items.push({
			id: `wf:${wf.id}`,
			kind: 'workflow',
			stepType: 'EmbedWorkflow',
			label: `Run ${wf.name}`,
			subtitle: 'Run another workflow',
			icon: 'workflow',
			category: 'control',
			workflowId: wf.id
		});
	}

	const q = query.trim().toLowerCase();
	if (!q) return items;
	return items.filter(
		(it) =>
			it.label.toLowerCase().includes(q) ||
			it.subtitle.toLowerCase().includes(q) ||
			it.stepType.toLowerCase().includes(q)
	);
}
