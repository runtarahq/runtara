import '../../../routes/layout.css';
import { page, userEvent } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core } from '#lib/api/client.js';
import type { ReplEvalRequest, ReplEvalResponse } from '#lib/api/types.js';
import ReplDrawer from './ReplDrawer.svelte';
import { ReplSessionState } from './repl.svelte';

describe('ReplDrawer.svelte (Chromium browser)', () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});

	it('renders ARIA region, evaluates expressions, displays nil/timing/trace, and unmounts repl-error on recovery', async () => {
		const session = new ReplSessionState();
		session.open = true;

		vi.spyOn(core, 'replEval').mockImplementation((req) => {
			if (req.source === '(+ 10 32)') {
				return Promise.resolve({
					success: true,
					value: 42,
					trace: req.trace
						? [
								{
									kind: 'eval',
									payload: { step_id: 'repl', step_type: 'Eval', message: 'evaluated 42' }
								}
							]
						: [],
					compileMs: 5,
					execMs: 2
				} satisfies ReplEvalResponse);
			}
			if (req.source === '(wf/log :info "hi")') {
				return Promise.resolve({
					success: true,
					value: null,
					trace: req.trace
						? [
								{
									kind: 'step_debug_end',
									payload: {
										step_id: 'log-1',
										step_name: 'Log message',
										outputs: { logged: true }
									}
								},
								{
									kind: 'log',
									payload: 'hi'
								}
							]
						: [],
					compileMs: 3,
					execMs: 1
				} satisfies ReplEvalResponse);
			}
			return Promise.resolve({
				success: false,
				error: 'Undefined symbol foo',
				compileMs: 1,
				execMs: 0
			} satisfies ReplEvalResponse);
		});

		const screen = await render(ReplDrawer, { session });
		const drawer = page.getByRole('region', { name: 'REPL' });
		await expect.element(drawer).toBeVisible();
		await expect.element(page.getByTestId('studio-repl-drawer')).toBeVisible();

		// Evaluate button is not labeled "Run"
		const evalBtn = page.getByTestId('repl-eval-btn');
		await expect.element(evalBtn).toBeVisible();
		expect(evalBtn.element().textContent?.trim()).not.toBe('Run');

		// Trace switch defaults to checked
		const traceSwitch = drawer.getByRole('switch', { name: 'Trace' });
		await expect.element(traceSwitch).toHaveAttribute('aria-checked', 'true');

		// Evaluate (+ 10 32)
		const input = page.getByTestId('repl-input');
		await userEvent.fill(input, '(+ 10 32)');
		await userEvent.click(evalBtn);

		await expect.element(page.getByTestId('repl-result')).toHaveTextContent('42');
		expect(screen.container.querySelector('[data-testid="repl-stdlib-badge"]')).toBeNull();
		await expect
			.poll(() => page.getByTestId('repl-timing').element().textContent ?? '')
			.toContain('5 ms');
		await expect
			.poll(() => page.getByTestId('repl-timing').element().textContent ?? '')
			.toContain('2 ms');
		await expect
			.poll(() => page.getByTestId('repl-trace').element().textContent ?? '')
			.toContain('#repl');
		await expect
			.poll(() => page.getByTestId('repl-trace').element().textContent ?? '')
			.toContain('evaluated 42');
		expect(screen.container.querySelector('[data-testid="repl-error"]')).toBeNull();

		// Null result renders as nil and renders step_debug_end + primitive payload trace events
		await userEvent.clear(input);
		await userEvent.fill(input, '(wf/log :info "hi")');
		await userEvent.click(evalBtn);
		await expect.element(page.getByTestId('repl-result')).toHaveTextContent('nil');
		await expect
			.poll(() => (page.getByTestId('repl-trace').element().textContent ?? '').replace(/\s+/g, ' '))
			.toContain('Log message (log-1)');
		await expect
			.poll(() => (page.getByTestId('repl-trace').element().textContent ?? '').replace(/\s+/g, ' '))
			.toContain('outputs: {"logged":true}');
		await expect
			.poll(() => (page.getByTestId('repl-trace').element().textContent ?? '').replace(/\s+/g, ' '))
			.toContain('log · hi');

		// Error mounts repl-error with role="alert"
		await userEvent.clear(input);
		await userEvent.fill(input, 'foo');
		await userEvent.click(evalBtn);
		const alertEl = page.getByTestId('repl-error');
		await expect.element(alertEl).toBeVisible();
		await expect.element(alertEl).toHaveAttribute('role', 'alert');
		await expect.element(alertEl).toHaveTextContent('Undefined symbol foo');

		// Recovery unmounts repl-error completely
		await userEvent.clear(input);
		await userEvent.fill(input, '(+ 10 32)');
		await userEvent.click(evalBtn);
		await expect.element(page.getByTestId('repl-result')).toHaveTextContent('42');
		expect(screen.container.querySelector('[data-testid="repl-error"]')).toBeNull();

		// Reset clears result & error
		await userEvent.click(page.getByTestId('repl-reset-btn'));
		expect(screen.container.querySelector('[data-testid="repl-result"]')).toBeNull();
		expect(screen.container.querySelector('[data-testid="repl-error"]')).toBeNull();
		await screen.unmount();
	});

	it('forwards optional RunPermissionsEditor selections to core.replEval (R2-8)', async () => {
		const session = new ReplSessionState();
		session.open = true;
		const captured: ReplEvalRequest[] = [];
		vi.spyOn(core, 'replEval').mockImplementation((req) => {
			captured.push(req);
			return Promise.resolve({
				success: true,
				value: 42,
				compileMs: 1,
				execMs: 1
			} satisfies ReplEvalResponse);
		});

		const screen = await render(ReplDrawer, { session });
		const details = page.getByTestId('repl-permissions-details');
		await expect.element(details).toBeVisible();
		await details.getByText('Run permissions').click();
		await details.getByRole('radio', { name: 'Narrowed' }).click();

		await expect
			.element(page.getByTestId('repl-permissions-narrowed'))
			.toHaveTextContent('Narrowed');
		await userEvent.fill(page.getByTestId('repl-input'), '(+ 1 2)');
		await userEvent.click(page.getByTestId('repl-eval-btn'));

		await expect.poll(() => captured.length).toBe(1);
		expect(captured[0].permissions).toEqual({
			start: { allow: {} },
			connections: 'declared',
			publicHttp: 'none',
			signal: 'lineage',
			control: 'children',
			reads: 'lineage'
		});
		await screen.unmount();
	});
});
