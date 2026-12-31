// The server's 400 from PUT /workflows/{id}/source carries `validationErrors`: the same
// kind of structured error the in-browser validator produces, but with step and field
// context the client cannot know (tenant connections, for one). They are turned into
// diagnostics here so the toolbar, the inspector and the problems list read one list
// (SYN-976; the dto is `ValidationErrorDto`, camelCase, in the generated client).
import type { DiagnosticView, FlowGraphView, SourceSpanView } from './types';

/** One `ValidationErrorDto`: what the server says is wrong and where. */
export interface ServerValidationError {
	code?: string | null;
	message: string;
	hint?: string | null;
	fieldName?: string | null;
	stepId?: string | null;
	line?: number | null;
	col?: number | null;
	endLine?: number | null;
	endCol?: number | null;
	/** The Split/While/WaitForSignal bodies holding `stepId`, outermost first. */
	graphPath?: string[] | null;
	/** The child workflow the error is in, when validation covered embedded children. */
	workflowId?: string | null;
}

/** `validationErrors` on a 400 from the source endpoint; empty for anything else. */
export function serverValidationErrorsOf(err: unknown): ServerValidationError[] {
	if (!isApiRefusal(err)) return [];
	const body = err.body as { validationErrors?: unknown } | null | undefined;
	const list = body?.validationErrors;
	if (!Array.isArray(list)) return [];
	return list.filter(isValidationError);
}

/** The 400 body as diagnostics, positioned on the step the server named. */
export function serverDiagnosticsOf(err: unknown, graph: FlowGraphView | null): DiagnosticView[] {
	return serverValidationErrorsOf(err).map((error) => toDiagnostic(error, graph));
}

function isApiRefusal(err: unknown): err is { status: number; body?: unknown } {
	return (
		typeof err === 'object' &&
		err !== null &&
		'status' in err &&
		err.status === 400 &&
		'body' in err
	);
}

function isValidationError(value: unknown): value is ServerValidationError {
	return (
		typeof value === 'object' &&
		value !== null &&
		'message' in value &&
		typeof value.message === 'string'
	);
}

/**
 * Where the error is. The graph's span is used when the step is this workflow's own,
 * because it carries real byte offsets the editor can underline. The server sends only a
 * line and column, so without a node the span has no byte range (`start`/`end` 0, which
 * `clampSpanToDoc` reads as "do not underline") while keeping the position for words.
 */
function spanOf(
	error: ServerValidationError,
	node: { span: SourceSpanView } | null
): SourceSpanView {
	if (node) return { ...node.span };
	const line = error.line ?? 1;
	const col = error.col ?? 1;
	return {
		start: 0,
		end: 0,
		startLine: line,
		startCol: col,
		endLine: error.endLine ?? line,
		endCol: error.endCol ?? col
	};
}

function toDiagnostic(error: ServerValidationError, graph: FlowGraphView | null): DiagnosticView {
	// Step ids are unique per graph, not across nested bodies or embedded workflows: a
	// same-named root node would be the wrong step, so only the root graph is looked up.
	const nested = (error.graphPath?.length ?? 0) > 0 || Boolean(error.workflowId);
	const stepId = error.stepId ?? undefined;
	const node = !nested && stepId ? (graph?.nodes.find((n) => n.id === stepId) ?? null) : null;

	const diag: DiagnosticView = {
		code: error.code || 'validation_error',
		severity: 'error',
		message: error.message,
		span: spanOf(error, node)
	};
	if (node) diag.nodeId = node.id;
	if (error.hint) diag.hint = error.hint;
	if (error.fieldName) diag.fieldName = error.fieldName;
	return diag;
}
