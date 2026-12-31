// Workflow settings › Records (spec 16, "How records behave"): the four settings in the
// customer's words, and how each declared state field shows in the Records table. No paths and
// no types: a field is named by its label and described by where it lands.
import type { LabelConcurrency, WorkflowConfigSummary } from '../types';
import { sentenceCase } from '../words';

export interface LabelConcurrencyChoice {
	value: LabelConcurrency;
	name: string;
	says: string;
	typical: string;
}

/** When a run starts for a label that already has a run in progress: one of four. */
export const LABEL_CONCURRENCY_CHOICES: readonly LabelConcurrencyChoice[] = [
	{
		value: 'allow',
		name: 'Run anyway',
		says: 'Runs for the same label may overlap.',
		typical: 'Runs that do not read and change the same record: notifications, look-ups.'
	},
	{
		value: 'queue',
		name: 'Wait in line',
		says: 'The new run waits until the one in progress ends, then starts, in the order they came.',
		typical: 'Records that runs change: one order, one ticket. Most records.'
	},
	{
		value: 'refuse',
		name: 'Turn it away',
		says: 'The new start is turned away at once. Nothing runs, nothing changes.',
		typical: 'Work that must not run twice at once, where the sender retries.'
	},
	{
		value: 'once',
		name: 'Only once',
		says: 'Turned away while a run is in progress, and also after one has finished. A failed or stopped run does not count.',
		typical: 'One-off work per label: the welcome email to each customer.'
	}
];

export function labelConcurrencyName(value: LabelConcurrency | undefined | null): string {
	return (
		LABEL_CONCURRENCY_CHOICES.find((c) => c.value === (value ?? 'allow')) ??
		LABEL_CONCURRENCY_CHOICES[0]
	).name;
}

export type RecordSwitch = 'labelRequired' | 'carryStateForward' | 'keepLatestPerLabel';

export const RECORD_SWITCHES: ReadonlyArray<{ key: RecordSwitch; label: string; says: string }> = [
	{
		key: 'labelRequired',
		label: 'Every run needs a label',
		says: 'A start without a label is turned away, so no run is left outside the records.'
	},
	{
		key: 'carryStateForward',
		label: "Start each run with the label's latest data",
		says: "A run begins with what the label's previous run saved, and adds to it. A run waiting in line gets what the run before it left."
	},
	{
		key: 'keepLatestPerLabel',
		label: "Keep each label's latest run",
		says: "Finished runs are cleared after 3 days. The record's data always stays; with this on, its latest run stays too, so its link and steps remain until a newer run replaces it."
	}
];

/** True when the workflow uses any of the four record settings. */
export function usesRecords(config: WorkflowConfigSummary): boolean {
	return (
		(config.labelConcurrency !== undefined && config.labelConcurrency !== 'allow') ||
		Boolean(config.labelRequired) ||
		Boolean(config.carryStateForward) ||
		Boolean(config.keepLatestPerLabel)
	);
}

/** The closed section's one line: "Wait in line · latest data · keeps latest run". */
export function recordsSummary(config: WorkflowConfigSummary): string {
	const parts = [labelConcurrencyName(config.labelConcurrency)];
	if (config.labelRequired) parts.push('label needed');
	if (config.carryStateForward) parts.push('latest data');
	if (config.keepLatestPerLabel) parts.push('keeps latest run');
	return parts.join(' · ');
}

// ---------------------------------------------------------------------------
// The columns of the Records table
// ---------------------------------------------------------------------------

export interface RecordColumn {
	name: string;
	label: string;
	shows: string;
}

function asRecord(raw: unknown): Record<string, unknown> {
	return raw && typeof raw === 'object' && !Array.isArray(raw)
		? (raw as Record<string, unknown>)
		: {};
}

/** A field's own label, else its name in words. */
export function fieldLabel(name: string, raw: unknown): string {
	const rec = asRecord(raw);
	const label = typeof rec.label === 'string' ? rec.label.trim() : '';
	return label || sentenceCase(name);
}

/** Where a declared state field lands in the Records table, in words (spec 16, "The table"). */
export function columnWords(raw: unknown): string {
	const rec = asRecord(raw);
	const type = typeof rec.type === 'string' ? rec.type : '';
	if (type === 'array') {
		const items = asRecord(rec.items);
		return items.type === 'object' ? 'one cell, a count; opens the list' : 'one cell, as chips';
	}
	if (type === 'object') {
		const n = Object.keys(asRecord(rec.properties)).length;
		if (n === 0) return 'one cell; opens its fields';
		return n === 1 ? 'its own column' : `${n} columns, one for each of its fields`;
	}
	return 'its own column';
}

/** Each declared state field, in the schema's order, with how it shows. */
export function recordColumns(state: Record<string, unknown> | undefined): RecordColumn[] {
	return Object.entries(state ?? {}).map(([name, raw]) => ({
		name,
		label: fieldLabel(name, raw),
		shows: columnWords(raw)
	}));
}

// ---------------------------------------------------------------------------
// Test run with a label (spec 16, "Where a label comes from": Run now asks for it)
// ---------------------------------------------------------------------------

export interface TestRunLabel {
	/** The dialog opens for the label even when the workflow takes no inputs. */
	asks: boolean;
	required: boolean;
	hint: string;
}

export function testRunLabel(config: WorkflowConfigSummary | undefined): TestRunLabel {
	const required = Boolean(config?.labelRequired);
	return {
		asks: config ? usesRecords(config) : false,
		required,
		hint: required
			? 'This workflow needs a label: a start without one is turned away.'
			: "The record's key. Leave it empty for a run outside the records."
	};
}

/** The label to send, or an error to show under the field. */
export function runLabelFromDraft(
	draft: string,
	required: boolean
): { runLabel?: string; error?: string } {
	const label = draft.trim();
	if (!label) return required ? { error: 'Give the run a label.' } : {};
	return { runLabel: label };
}
