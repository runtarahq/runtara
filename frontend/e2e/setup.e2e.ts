import AxeBuilder from '@axe-core/playwright';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test, type Locator, type Page } from '@playwright/test';
import {
	apiFetch,
	clearApiIntercepts,
	interceptApiStatus,
	number,
	open,
	reload,
	sendMcpInitialize,
	topicsHeld,
	waitForRouteReady
} from './helpers';

// All tests in this file run sequentially on the fresh (uninitialized) containerized DB
// before the `seed` project resets and seeds the Acme workspace.
test.describe.configure({ mode: 'serial' });

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

function resetFreshStack() {
	if (process.env.E2E_BASE_URL) return;
	execFileSync(process.execPath, [path.join(root, 'scripts/e2e-stack.mjs'), 'reset'], {
		cwd: root,
		stdio: 'inherit'
	});
}

async function audit(page: Page, ready: Locator) {
	await waitForRouteReady(page, ready);
	const result = await new AxeBuilder({ page })
		.withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa'])
		.analyze();
	const problems = result.violations.map(
		(v) =>
			`${v.id}: ${v.help} (${v.nodes
				.map((n) => n.target.join(' '))
				.slice(0, 3)
				.join(', ')})`
	);
	expect(problems).toEqual([]);
}

async function expectNoHorizontalOverflow(page: Page, ready: Locator) {
	await waitForRouteReady(page, ready);
	const overflow = await page.evaluate(
		() => document.documentElement.scrollWidth - window.innerWidth
	);
	expect(overflow).toBeLessThanOrEqual(0);
}

test('fresh /welcome: phone fit, a11y, validation, back navigation, and reload persistence', async ({
	page
}) => {
	// Visiting / on an uninitialized DB redirects to /welcome
	await open(page, '/');
	await expect(page).toHaveURL(/\/welcome/);

	// Phone viewport check on Page 1
	await page.setViewportSize({ width: 390, height: 844 });
	await expectNoHorizontalOverflow(page, page.getByTestId('setup-primary'));
	await expect(page.getByTestId('setup-primary')).toBeInViewport();
	await page.getByTestId('area-other').click();
	await expect(page.getByTestId('setup-primary')).toBeInViewport();
	await page.getByTestId('area-other').click();

	// Desktop layout geometry & a11y on Page 1
	await page.setViewportSize({ width: 1360, height: 900 });
	const bar = page.getByRole('progressbar', { name: 'Setup' });
	await waitForRouteReady(page, bar);
	await expect(bar).toHaveAttribute('aria-valuemax', '5');
	await expect(bar.getByTestId('setup-stage')).toHaveCount(5);
	await audit(page, page.getByTestId('area-documents'));

	await page.getByTestId('area-documents').click();
	await page.getByTestId('area-other').click();
	await expect(page.getByText('What should Runtara take care of?')).toBeVisible();
	await page.getByTestId('something-else').fill("Chase customers who haven't paid after 30 days");
	await audit(page, page.getByTestId('something-else'));
	await page.getByTestId('setup-primary').click();

	// Page 3: empty/whitespace validation & 422 invalid_name alert
	await expect(page.getByRole('heading', { name: 'Tell us about your company.' })).toBeVisible();
	await audit(page, page.locator('[data-testid="setup-page"][data-page="3"]'));
	await page.getByTestId('company-name').fill('   ');
	await expect(page.getByTestId('setup-primary')).toBeDisabled();
	await expect(page.getByTestId('setup-primary')).toHaveText('Name your company');

	await page.getByTestId('company-name').fill('Nordic Gear');
	await expect(page.getByText('What does Nordic Gear do?')).toBeVisible();
	await page
		.getByTestId('company-description')
		.fill('We sell outdoor gear online and in 12 stores.');
	await interceptApiStatus(
		page,
		'/api/onboarding/setup',
		422,
		{ success: false, error: 'invalid_name', message: 'Give your company a name.' },
		'PATCH'
	);
	await page.getByTestId('setup-primary').click();
	await expect(page.getByRole('alert')).toHaveText('Give your company a name.');
	await expect(page.getByTestId('setup-page')).toHaveAttribute('data-page', '3');
	await clearApiIntercepts(page);

	// Advance to Page 4: structure radiogroup keyboard nav & a11y
	await page.getByTestId('setup-primary').click();
	await expect(page.getByRole('heading', { name: 'How is your work organised?' })).toBeVisible();
	await audit(page, page.locator('[data-testid="setup-page"][data-page="4"]'));
	const orgGroup = page.getByRole('radiogroup', { name: 'How is your work organised?' });
	const orgRadios = orgGroup.getByRole('radio');
	await orgRadios.first().focus();
	await page.keyboard.press('ArrowDown');
	await expect(orgRadios.nth(1)).toBeFocused();

	await page.getByTestId('structure-team').click();
	await page.getByTestId('setup-primary').click();

	// Page 5: suggested spaces, duplicate error, edit chips
	await expect(page.getByRole('heading', { name: "Here's a starting point." })).toBeVisible();
	await audit(page, page.getByTestId('add-function'));
	await page.getByTestId('add-function').fill('marketing');
	await page.getByTestId('add-function').press('Enter');
	await expect(page.getByRole('alert')).toHaveText('Marketing is already here.');

	await page.getByRole('button', { name: 'Remove Support' }).click();
	await page.getByTestId('add-function').fill('Partnerships');
	await page.getByTestId('add-function').press('Enter');
	await page.getByRole('button', { name: 'Looks right' }).click();

	// Page 6: local auth mode explains invitations require OIDC and lets the operator continue
	await expect(page.getByRole('heading', { name: 'Invite your team.' })).toBeVisible();
	await audit(page, page.locator('[data-testid="setup-page"][data-page="6"]'));
	await expect(page.getByTestId('setup-invite-unavailable-local')).toBeVisible();
	await expect(page.getByTestId('setup-invite-emails')).toHaveCount(0);
	await expect(page.getByTestId('setup-primary')).toBeEnabled();
	await expect(page.getByTestId('setup-primary')).toHaveText('Next');

	// Advance to Page 7 and verify reload + Back navigation
	const savePage7 = page.waitForResponse(
		(res) =>
			res.url().includes('/api/onboarding/setup') && res.request().method() === 'PATCH' && res.ok()
	);
	await page.getByTestId('setup-primary').click();
	await expect(page.getByRole('heading', { name: 'Connect your AI tools.' })).toBeVisible();
	await savePage7;
	await reload(page);
	await expect(page.getByTestId('setup-page')).toHaveAttribute('data-page', '7');

	await page.getByTestId('setup-back').click();
	await expect(page.getByTestId('setup-page')).toHaveAttribute('data-page', '6');
	await expect(page.getByTestId('setup-invite-unavailable-local')).toBeVisible();
	await page.getByTestId('setup-primary').click();
	await expect(page.getByTestId('setup-page')).toHaveAttribute('data-page', '7');

	// Page 7: connect Claude via REAL MCP JSON-RPC initialize over SSE!
	await page.getByTestId('tool-claude').click();
	await expect(page.getByTestId('tool-status')).toHaveText('Waiting for Claude…');
	await audit(page, page.getByTestId('connect-how'));
	await expect.poll(() => topicsHeld(page)).toContain('onboarding:ai-tool');

	const apiKey = await apiFetch<{ key: string }>('POST', '/api/runtime/api-keys', {
		name: 'Onboarding MCP verify'
	});
	await sendMcpInitialize(apiKey.key);
	await expect(page.getByTestId('tool-status')).toHaveText('Claude is connected.', {
		timeout: 15_000
	});
	await expect.poll(() => topicsHeld(page)).not.toContain('onboarding:ai-tool');

	// Finish setup -> Fresh home with neutral zeroes & empty states
	await page.getByTestId('setup-primary').click();
	await expect(page).toHaveURL('/');
	await expect(page.getByTestId('space-heading')).toHaveText('Nordic Gear');
	await expect(page.getByTestId('space-line')).toHaveText('5 spaces · 0 workflows');
	for (const id of ['n-runs', 'n-handoffs', 'n-waiting', 'n-failing']) {
		expect(await number(page, id)).toBe(0);
	}
	await expect(page.getByTestId('n-failing').locator('[data-value]')).toHaveClass(/text-ink/);
	await expect(page.getByTestId('space-card')).toHaveCount(5);
	await expect(page.getByTestId('space-card').first().getByTestId('card-status')).toHaveText(
		'Nothing here yet'
	);
	await expect(page.getByTestId('space-card').first().locator('svg rect')).toHaveCount(0);

	await page.getByRole('radio', { name: 'Needs attention · 0' }).click();
	await expect(page.getByTestId('spaces-attention-empty')).toHaveText(
		'No spaces need attention right now.'
	);
	await page.getByRole('radio', { name: 'All · 5' }).click();

	await expect(page.getByTestId('gs-first_workflow')).toHaveAttribute('data-state', 'open');
	await expect(page.getByTestId('gs-decide_next')).toHaveCount(0);
	await expect(page.getByTestId('gs-ai_tool')).toContainText('Connected to Claude');
	await expect(page.getByTestId('gs-invite')).toHaveAttribute('data-state', 'open');

	// Verify fresh empty states on Activity, Library, Waiting, Waiting/Questions
	await page.goto('/activity');
	await expect(page.getByTestId('activity-empty')).toHaveText(
		'No runs yet. A run appears here the moment something starts a workflow.'
	);

	await page.goto('/library/workflows');
	await expect(page.getByTestId('library-empty')).toHaveText('No workflows in Nordic Gear yet.');
	await page.goto('/library/connections');
	await expect(page.getByTestId('library-empty')).toHaveText(
		'No connections yet. You connect an app the first time a workflow needs one, and it is kept here.'
	);
	await page.goto('/library/records');
	await expect(page.getByTestId('library-empty')).toContainText('No records here yet.');

	await page.goto('/waiting');
	await expect(page.getByTestId('inbox-empty')).toHaveText('Nothing is waiting on you.');
	await page.getByRole('radio', { name: 'My teams · 0' }).click();
	await expect(page.getByTestId('inbox-empty')).toHaveText('Nothing is waiting on your teams.');

	await page.goto('/waiting/questions');
	await expect(page.getByTestId('questions-empty')).toHaveText('Nothing is waiting on you.');
	await page.getByRole('radio', { name: 'My teams · 0' }).click();
	await expect(page.getByTestId('questions-empty')).toHaveText('Nothing is waiting on your teams.');

	// Local auth mode shows the active operator and local-auth invite notice on /settings/members
	await page.goto('/settings/members');
	await expect(page.getByTestId('invite-unavailable-local')).toBeVisible();
	await expect(page.getByTestId('team')).toContainText('Local User');

	// First workflow from Getting started -> send sample -> saved in Finance -> Getting started checks off
	await page.goto('/');
	await page.getByTestId('gs-first_workflow').getByRole('link', { name: 'Start' }).click();
	await expect(page.getByRole('heading', { name: 'New workflow' })).toBeVisible();
	await page.getByTestId('lives-in').selectOption({ label: 'Finance' });
	await page.getByTestId('source-request').click();
	await expect(page.getByTestId('listening')).toBeVisible();
	await expect.poll(() => topicsHeld(page)).toContainEqual(expect.stringMatching(/^start:/));
	await page.getByTestId('send-sample').click();
	await expect(page.getByTestId('received')).toHaveText('Received', { timeout: 15_000 });
	await page.getByTestId('workflow-name').fill('First Finance Flow');
	await page.getByTestId('save-later').click();

	await expect(page).toHaveURL('/s/finance');
	await expect(page.getByTestId('workflow-row')).toContainText(['First Finance Flow']);
	await page.goto('/');
	await expect(page.getByTestId('gs-first_workflow')).toHaveAttribute('data-state', 'done');
	await expect(page.getByTestId('gs-decide_next')).toHaveAttribute('data-state', 'open');

	// Dismiss Getting started persists across reload
	await page.getByRole('button', { name: 'Dismiss Getting started' }).click();
	await expect(page.getByTestId('getting-started')).toHaveCount(0);
	await reload(page);
	await waitForRouteReady(page, page.getByTestId('space-heading'));
	await expect(page.getByTestId('getting-started')).toHaveCount(0);

	// Reopening /welcome?page=7&back=/settings returns cleanly, and external ?back= is rejected
	await page.goto('/settings');
	await page.getByRole('link', { name: 'Connect another' }).click();
	await expect(page).toHaveURL(/\/welcome\?page=7&back=(%2F|\/)settings/);
	await page.getByRole('link', { name: 'Back' }).click();
	await expect(page).toHaveURL('/settings');

	await open(page, '/welcome?page=7&back=//evil.com');
	await page.getByTestId('setup-primary').click();
	await expect(page).toHaveURL('/');
});

test('Start clean skips Page 5, omits Works in on Page 6, and lists workflows directly', async ({
	page
}) => {
	test.setTimeout(120_000);
	resetFreshStack();

	await open(page, '/welcome');
	await page.getByTestId('setup-primary').click();
	await page.getByTestId('company-name').fill('Nordic Clean');
	await page.getByTestId('setup-primary').click();
	await page.getByTestId('structure-clean').click();
	await page.getByTestId('setup-primary').click();

	// Page 5 is skipped; Page 6 opens directly without Works in.
	await expect(page.getByRole('heading', { name: 'Invite your team.' })).toBeVisible();
	await expect(page.getByTestId('setup-invite-space')).toHaveCount(0);
	await expect(page.getByTestId('setup-invite-unavailable-local')).toBeVisible();
	await page.getByTestId('setup-primary').click();

	await expect(page.getByRole('heading', { name: 'Connect your AI tools.' })).toBeVisible();
	await page.getByTestId('setup-primary').click();

	await expect(page).toHaveURL('/');
	await expect(page.getByTestId('space-heading')).toHaveText('Nordic Clean');
	await expect(page.getByTestId('space-line')).toHaveText('0 workflows');
	await expect(page.getByRole('heading', { name: 'Spaces' })).toHaveCount(0);
	await expect(page.getByRole('heading', { name: 'Workflows' })).toBeVisible();
	await expect(page.getByText('No workflows in Nordic Clean yet.')).toBeVisible();
});
