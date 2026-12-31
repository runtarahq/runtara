// The server's 400 body from PUT /workflows/{id}/source carries structured
// `validationErrors` (camelCase dto). The studio keeps them as diagnostics so the
// toolbar, the inspector and the problems list read one list (SYN-976).
import { describe, expect, it } from 'vitest';
import { serverDiagnosticsOf, serverValidationErrorsOf } from './server-errors';
import type { FlowGraphView, SourceSpanView } from './types';

const SPAN: SourceSpanView = {
	start: 40,
	end: 80,
	startLine: 10,
	startCol: 13,
	endLine: 10,
	endCol: 53
};

const graph = {
	nodes: [{ id: 'ai-1', span: SPAN }]
} as unknown as FlowGraphView;

function refused(body: unknown, status = 400): Error {
	return Object.assign(new Error('Connection validation failed'), {
		status,
		code: 'workflow_validation_error',
		body
	});
}

function bodyWith(validationErrors: unknown[]): unknown {
	return {
		success: false,
		error: 'workflow_validation_error',
		code: 'workflow_validation_error',
		message: 'Connection validation failed',
		validationErrors
	};
}

const CONNECTION_ERROR = {
	code: 'E042',
	message: "Agent 'ai-tools' requires a connection (:connection)",
	fieldName: 'connection_id',
	stepId: 'ai-1',
	line: 12,
	col: 5,
	endLine: 12,
	endCol: 40
};

describe('serverValidationErrorsOf', () => {
	it('reads validationErrors off a 400 from the source endpoint', () => {
		expect(serverValidationErrorsOf(refused(bodyWith([CONNECTION_ERROR])))).toEqual([
			CONNECTION_ERROR
		]);
	});

	it('ignores other statuses, other bodies and thrown non-API errors', () => {
		expect(serverValidationErrorsOf(refused(bodyWith([CONNECTION_ERROR]), 409))).toEqual([]);
		expect(serverValidationErrorsOf(refused({ current: {} }))).toEqual([]);
		expect(serverValidationErrorsOf(new Error('boom'))).toEqual([]);
		expect(serverValidationErrorsOf(null)).toEqual([]);
	});

	it('drops entries that are not validation errors', () => {
		expect(serverValidationErrorsOf(refused(bodyWith([CONNECTION_ERROR, 'nope', 7])))).toEqual([
			CONNECTION_ERROR
		]);
	});
});

describe('serverDiagnosticsOf', () => {
	it('maps the dto onto a DiagnosticView with the step and its field', () => {
		const [diag] = serverDiagnosticsOf(refused(bodyWith([CONNECTION_ERROR])), graph);

		expect(diag.code).toBe('E042');
		expect(diag.severity).toBe('error');
		expect(diag.message).toBe(CONNECTION_ERROR.message);
		expect(diag.nodeId).toBe('ai-1');
		expect(diag.fieldName).toBe('connection_id');
		// The step's own span has byte offsets the editor can underline.
		expect(diag.span).toEqual(SPAN);
	});

	it('carries no byte range when the step is not in this graph', () => {
		const [unknownStep] = serverDiagnosticsOf(
			refused(bodyWith([{ ...CONNECTION_ERROR, stepId: 'gone-1' }])),
			graph
		);
		expect(unknownStep.nodeId).toBeUndefined();
		expect(unknownStep.fieldName).toBe('connection_id');
		// A line and column, but 0/0 offsets: the code pane must not underline byte 0.
		expect(unknownStep.span).toEqual({
			start: 0,
			end: 0,
			startLine: 12,
			startCol: 5,
			endLine: 12,
			endCol: 40
		});
	});

	it('does not match a step inside a nested body or an embedded child workflow', () => {
		for (const nested of [{ graphPath: ['split-1'] }, { workflowId: 'wf-child' }]) {
			const [diag] = serverDiagnosticsOf(
				refused(bodyWith([{ ...CONNECTION_ERROR, ...nested }])),
				graph
			);
			// 'ai-1' here is a root step: a same-named step elsewhere is a different step.
			expect(diag.nodeId).toBeUndefined();
			expect(diag.span).toEqual({
				start: 0,
				end: 0,
				startLine: 12,
				startCol: 5,
				endLine: 12,
				endCol: 40
			});
		}
	});

	it('treats an error with no step and no graph as a position-less diagnostic', () => {
		const [diag] = serverDiagnosticsOf(
			refused(bodyWith([{ code: 'E042', message: 'no step', fieldName: null, stepId: null }])),
			null
		);
		expect(diag.nodeId).toBeUndefined();
		expect(diag.fieldName).toBeUndefined();
		expect(diag.span).toEqual({
			start: 0,
			end: 0,
			startLine: 1,
			startCol: 1,
			endLine: 1,
			endCol: 1
		});
	});
});
