import type { Edge, Node } from '@xyflow/svelte';
import type { Id, RunStep, Start } from '#lib/api/types.js';
import type { StepIconKey } from './catalog.js';
import type { EdgeInsertTarget, FinishCallerRef } from './graph.js';

export interface FoldedHelperInfo {
	id: Id;
	name: string;
	label: string;
	summary: string;
	icon: StepIconKey;
}

export interface StartNodeData extends Record<string, unknown> {
	label: string;
	sublabel?: string | null;
	sourceType?: Start['type'];
	runMode?: boolean;
}

export interface StepNodeData extends Record<string, unknown> {
	stepId: Id;
	name: string;
	kindLabel: string;
	summary: string;
	icon: StepIconKey;
	breakpoint?: boolean;
	problemCount: number;
	problemSeverity?: 'error' | 'warning';
	helpers: FoldedHelperInfo[];
	helpersExpanded: boolean;
	runStatus?: RunStep['status'];
	durationLabel?: string | null;
	runSummary?: string | null;
	faded?: boolean;
}

export interface PillNodeData extends Record<string, unknown> {
	pillId: string;
	ownerStepId: Id;
	label: string;
	tone?: 'default' | 'warning' | 'error' | 'otherwise' | 'parallel';
	faded?: boolean;
}

export interface EndPillNodeData extends Record<string, unknown> {
	stepId?: Id;
	variant: 'finish' | 'implicit' | 'error';
	label: string;
	detail?: string | null;
	copyIndex?: number;
	totalCopies?: number;
	callers?: FinishCallerRef[];
	afterStepId?: Id;
	afterTarget?: EdgeInsertTarget;
	problemSeverity?: 'error' | 'warning';
	problemCode?: string;
	runStatus?: RunStep['status'];
	faded?: boolean;
}

export interface BoxNodeData extends Record<string, unknown> {
	stepId: Id;
	boxKind: 'Split' | 'While';
	title: string;
	summary: string;
	problemCount: number;
	problemSeverity?: 'error' | 'warning';
	iterationStats?: { completed: number; total: number; failed: number };
	runStatus?: RunStep['status'];
	faded?: boolean;
}

export interface JoinBarNodeData extends Record<string, unknown> {
	ownerStepId: Id;
	label: string;
	width: number;
	faded?: boolean;
}

export interface NoteNodeData extends Record<string, unknown> {
	noteId: Id;
	text: string;
	anchorStepId?: Id | null;
}

export interface OrphanGroupNodeData extends Record<string, unknown> {
	groupId: string;
	rootStepId: Id;
	stepIds: Id[];
	label: string;
	width: number;
	height: number;
}

export interface SpacerNodeData extends Record<string, unknown> {
	width: number;
	height: number;
}

export type StartFlowNode = Node<StartNodeData, 'start'>;
export type StepFlowNode = Node<StepNodeData, 'step'>;
export type PillFlowNode = Node<PillNodeData, 'pill'>;
export type EndPillFlowNode = Node<EndPillNodeData, 'endPill'>;
export type BoxFlowNode = Node<BoxNodeData, 'box'>;
export type JoinBarFlowNode = Node<JoinBarNodeData, 'joinBar'>;
export type NoteFlowNode = Node<NoteNodeData, 'note'>;
export type OrphanGroupFlowNode = Node<OrphanGroupNodeData, 'orphanGroup'>;
export type SpacerFlowNode = Node<SpacerNodeData, 'spacer'>;

export type FlowNode =
	| StartFlowNode
	| StepFlowNode
	| PillFlowNode
	| EndPillFlowNode
	| BoxFlowNode
	| JoinBarFlowNode
	| NoteFlowNode
	| OrphanGroupFlowNode
	| SpacerFlowNode;

export interface PlusEdgeData extends Record<string, unknown> {
	insertTarget?: EdgeInsertTarget;
	tone?: 'default' | 'ink' | 'faded' | 'error' | 'dashed';
	label?: string;
	emptyPrompt?: boolean;
}

export type FlowEdge = Edge<PlusEdgeData, 'plus'>;
