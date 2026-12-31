// Seeds the containerized runtara-server through its real HTTP API and writes
// `e2e/.seed-manifest.json` with all server-generated IDs for Playwright specs.
//
// Can be run directly (`node e2e/seed.ts`) or as Playwright's `seed` setup project.
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import initSeal, { seal } from 'seal-wasm/web';

const here = path.dirname(fileURLToPath(import.meta.url));
export const MANIFEST_PATH = path.join(here, '.seed-manifest.json');

export interface SeedManifest {
	apiBaseUrl: string;
	tenantId: string;
	topSpaceId: string;
	me: {
		id: string;
		name: string;
		initials: string;
		email: string | null;
	};
	dimensions: {
		teamId: string;
		regionId: string;
	};
	spaces: {
		marketing: string;
		content: string;
		paid: string;
		search: string;
		social: string;
		sales: string;
		operations: string;
		inventory: string;
		finance: string;
		payables: string;
		vendorBills: string;
		support: string;
		emea: string;
		dach: string;
		uk: string;
		nordics: string;
		americas: string;
		apac: string;
	};
	connections: {
		stripe: string;
		shopify: string;
		slack: string;
		hubspot: string;
		linkedin: string;
	};
	workflows: {
		pass: string;
		searchAds: string;
		fail: string;
		controllable: string;
		approval: string;
		slow: string;
		child: string;
		parent: string;
		webhook: string;
		studio: string;
	};
	runs: {
		completedId: string;
		failedId: string;
		parentId: string;
		childId: string;
		approvalRunIds: string[];
		labeledRunLabel: string;
	};
	decisions: {
		openIds: string[];
		actionKey: string;
		questionKey: string;
	};
	apiKeys: {
		mcp: { id: string; name: string; key: string };
		extra: { id: string; name: string; key: string };
	};
}

export function getApiBaseUrl(): string {
	const port = process.env.RUNTARA_API_PORT ?? '17001';
	return (process.env.RUNTARA_UI_API_BASE_URL ?? `http://127.0.0.1:${port}`).replace(/\/$/, '');
}

let sealReady = false;
async function ensureSealLoaded(): Promise<void> {
	if (sealReady) return;
	const require = createRequire(import.meta.url);
	const wasmPath = require.resolve('seal-wasm/web/seal_format_bg.wasm');
	const wasmBytes = readFileSync(wasmPath);
	await initSeal({ module_or_path: wasmBytes });
	sealReady = true;
}

async function sealSecretsNode(
	offer: {
		public_key: string;
		kid: string;
		keyset: string;
		item: string;
		field: string;
		policy: unknown;
	},
	secrets: Record<string, string>
): Promise<Record<string, unknown>> {
	await ensureSealLoaded();
	const bytes = new TextEncoder().encode(JSON.stringify(secrets));
	try {
		return JSON.parse(
			seal(
				offer.public_key,
				offer.kid,
				offer.keyset,
				offer.item,
				offer.field,
				bytes,
				JSON.stringify(offer.policy)
			)
		) as Record<string, unknown>;
	} finally {
		bytes.fill(0);
	}
}

async function api<T = unknown>(method: string, apiPath: string, body?: unknown): Promise<T> {
	const url = `${getApiBaseUrl()}${apiPath}`;
	const res = await fetch(url, {
		method,
		headers: body !== undefined ? { 'Content-Type': 'application/json' } : {},
		body: body !== undefined ? JSON.stringify(body) : undefined
	});
	const text = await res.text();
	if (!res.ok) {
		throw new Error(`${method} ${apiPath} failed (${res.status}): ${text}`);
	}
	if (!text) return undefined as T;
	const json = JSON.parse(text) as { success?: boolean; data?: T } | T;
	if (
		json &&
		typeof json === 'object' &&
		'success' in json &&
		'data' in json &&
		json.data !== undefined
	) {
		return json.data;
	}
	return json as T;
}

async function waitFor<T>(
	label: string,
	fn: () => Promise<T | null | undefined | false>,
	timeoutMs = 30_000,
	intervalMs = 250
): Promise<T> {
	const deadline = Date.now() + timeoutMs;
	let lastErr: unknown = null;
	while (Date.now() < deadline) {
		try {
			const result = await fn();
			if (result) return result;
		} catch (err) {
			lastErr = err;
		}
		await new Promise((r) => setTimeout(r, intervalMs));
	}
	const lastMsg =
		lastErr instanceof Error
			? lastErr.message
			: typeof lastErr === 'string'
				? lastErr
				: lastErr
					? JSON.stringify(lastErr)
					: '';
	throw new Error(`Timed out waiting for ${label}${lastMsg ? ` (last error: ${lastMsg})` : ''}`);
}

async function createSealedConnection(opts: {
	title: string;
	integrationId: string;
	spaceId: string;
	params: Record<string, unknown>;
	secrets: Record<string, string>;
}): Promise<string> {
	const connectionParameters: Record<string, unknown> = { ...opts.params };
	for (const key of Object.keys(opts.secrets)) {
		connectionParameters[key] = { $entered: true };
	}
	const offerRes = await api<{
		connectionId: string;
		offer: {
			public_key: string;
			kid: string;
			keyset: string;
			item: string;
			field: string;
			policy: unknown;
		};
	}>('POST', '/api/runtime/connections/offer', {
		title: opts.title,
		integrationId: opts.integrationId,
		connectionParameters,
		spaceId: opts.spaceId
	});
	const sealed = await sealSecretsNode(offerRes.offer, opts.secrets);
	const created = await api<{ connectionId: string }>('POST', '/api/runtime/connections', {
		title: opts.title,
		integrationId: opts.integrationId,
		connectionId: offerRes.connectionId,
		connectionParameters,
		sealedSecrets: sealed,
		spaceId: opts.spaceId
	});
	return created.connectionId;
}

async function createCompiledWorkflow(opts: {
	name: string;
	description: string;
	spaceId: string;
	tags?: string[];
	lispSource: string;
}): Promise<string> {
	const created = await api<{ id: string }>('POST', '/api/runtime/workflows/create', {
		name: opts.name,
		description: opts.description,
		spaceId: opts.spaceId,
		tags: opts.tags ?? []
	});
	const id = created.id;
	const updated = await api<{ version?: number; currentVersionNumber?: number }>(
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(id)}/update`,
		{ lispSource: opts.lispSource }
	);
	const version = Number(updated?.version ?? updated?.currentVersionNumber ?? 1) || 1;
	await api(
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(id)}/versions/${version}/compile`,
		{}
	);
	await api(
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(id)}/versions/${version}/set-current`,
		{}
	);
	await api('PATCH', `/api/runtime/workflows/${encodeURIComponent(id)}/placement`, {
		spaceId: opts.spaceId,
		tags: opts.tags ?? []
	});
	return id;
}

async function executeWorkflow(
	workflowId: string,
	inputs: Record<string, unknown> = {},
	opts: { parentInstanceId?: string; runLabel?: string } = {}
): Promise<string> {
	const res = await api<{ instanceId?: string; id?: string }>(
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(workflowId)}/execute`,
		{
			inputs: { data: inputs, variables: {} },
			...(opts.parentInstanceId ? { parentInstanceId: opts.parentInstanceId } : {}),
			...(opts.runLabel ? { runLabel: opts.runLabel } : {})
		}
	);
	const runId = res.instanceId ?? res.id;
	if (!runId) {
		throw new Error(
			`Execute workflow ${workflowId} returned no instanceId: ${JSON.stringify(res)}`
		);
	}
	return runId;
}

async function waitForRunStatus(
	runId: string,
	expected: string | string[],
	timeoutMs = 30_000
): Promise<{ id: string; status: string }> {
	const wanted = Array.isArray(expected) ? expected : [expected];
	return waitFor(
		`run ${runId} to reach ${wanted.join('|')}`,
		async () => {
			const run = await api<{ id: string; status: string }>(
				'GET',
				`/api/runtime/workflows/instances/${encodeURIComponent(runId)}`
			);
			return wanted.includes(run.status) ? run : null;
		},
		timeoutMs
	);
}

/**
 * Seeds the live E2E container stack. Pass `reset: true` to recreate a fresh empty stack first
 * (used between the `fresh` onboarding project and the `seeded-*` projects).
 */
export async function seedE2eStack(opts: { reset?: boolean } = {}): Promise<SeedManifest> {
	if (opts.reset && !process.env.E2E_BASE_URL) {
		const root = path.resolve(here, '..');
		execFileSync(process.execPath, [path.join(root, 'scripts/e2e-stack.mjs'), 'reset'], {
			cwd: root,
			stdio: 'inherit'
		});
	}

	// 1. Complete onboarding & workspace setup
	await api('PATCH', '/api/onboarding/setup', {
		page: 7,
		areas: ['orders', 'approvals'],
		company: { name: 'Acme', description: 'Outdoor gear retailer' },
		structure: 'team_region'
	});

	const org = await api<{
		dimensions: Array<{ id: string; key: string; name: string }>;
		spaces: Array<{ id: string; name: string; dimensionId: string | null }>;
	}>('POST', '/api/onboarding/organisation', {
		structure: 'team_region',
		dimensions: [
			{
				key: 'team',
				name: 'Function',
				noun: 'team',
				noneLabel: 'No team',
				values: ['Marketing', 'Sales', 'Operations', 'Finance', 'Support']
			},
			{
				key: 'region',
				name: 'Region',
				noun: 'region',
				noneLabel: 'No region',
				values: ['EMEA', 'Americas', 'APAC']
			}
		]
	});

	await api('POST', '/api/onboarding/setup/finish', {});
	await api('PATCH', '/api/runtime/workspace', {
		name: 'Acme',
		description: 'Outdoor gear retailer',
		timeZone: 'Europe/Berlin'
	});
	await api('POST', '/api/onboarding/getting-started/dismiss', {}).catch(() => undefined);

	const workspace = await api<{
		topSpaceId: string;
		me: { id: string; name: string; initials: string };
	}>('GET', '/api/runtime/workspace');
	const meInfo = await api<{ email: string | null; org_id: string }>('GET', '/api/runtime/me');

	const teamDim = org.dimensions.find((d) => d.key === 'team') ?? org.dimensions[0];
	const regionDim = org.dimensions.find((d) => d.key === 'region') ?? org.dimensions[1];
	const findSpace = (name: string) => {
		const sp = org.spaces.find((s) => s.name === name);
		if (!sp) throw new Error(`Seeded space "${name}" not found in organisation response`);
		return sp.id;
	};

	const marketing = findSpace('Marketing');
	const sales = findSpace('Sales');
	const operations = findSpace('Operations');
	const finance = findSpace('Finance');
	const support = findSpace('Support');
	const emea = findSpace('EMEA');
	const americas = findSpace('Americas');
	const apac = findSpace('APAC');

	// Set Operations icon so space-icons tests see a seeded icon vs letter fallback on Support
	await api('PATCH', `/api/runtime/spaces/${encodeURIComponent(operations)}`, { icon: '📦' });

	// Nested sub-spaces
	const createSub = async (name: string, parentId: string, dimensionId: string) => {
		const sp = await api<{ id: string }>('POST', '/api/runtime/spaces', {
			name,
			parentId,
			dimensionId
		});
		return sp.id;
	};

	// Create sibling sub-spaces sequentially so server creation order is deterministic.
	const content = await createSub('Content', marketing, teamDim.id);
	const paid = await createSub('Paid', marketing, teamDim.id);
	const inventory = await createSub('Inventory', operations, teamDim.id);
	const payables = await createSub('Payables', finance, teamDim.id);
	const dach = await createSub('DACH', emea, regionDim.id);
	const nordics = await createSub('Nordics', emea, regionDim.id);
	const uk = await createSub('UK', emea, regionDim.id);
	const search = await createSub('Search', paid, teamDim.id);
	const social = await createSub('Social', paid, teamDim.id);
	const vendorBills = await createSub('Vendor bills', payables, teamDim.id);

	// 2. Connections (sealed with real seal-wasm)
	const [stripe, shopify, slack, hubspot, linkedin] = await Promise.all([
		createSealedConnection({
			title: 'Stripe',
			integrationId: 'stripe_api_key',
			spaceId: finance,
			params: {},
			secrets: { secret_key: 'sk_test_e2e_seed_stripe_key' }
		}),
		createSealedConnection({
			title: 'Shopify',
			integrationId: 'shopify_access_token',
			spaceId: operations,
			params: { shop_domain: 'acme-outdoor.myshopify.com', api_version: '2024-10' },
			secrets: { access_token: 'shpat_e2e_seed_shopify_token' }
		}),
		createSealedConnection({
			title: 'Slack',
			integrationId: 'slack_bot',
			spaceId: operations,
			params: {},
			secrets: {
				bot_token: 'xoxb-e2e-seed-slack-bot-token',
				signing_secret: 'e2e-seed-slack-signing-secret'
			}
		}),
		createSealedConnection({
			title: 'HubSpot',
			integrationId: 'http_api_key',
			spaceId: marketing,
			params: {
				base_url: 'https://api.hubapi.com',
				header_name: 'Authorization',
				value_format: 'Bearer {}'
			},
			secrets: { api_key: 'pat-e2e-seed-hubspot-key' }
		}),
		createSealedConnection({
			title: 'LinkedIn',
			integrationId: 'http_bearer',
			spaceId: paid,
			params: { base_url: 'https://api.linkedin.com' },
			secrets: { token: 'e2e-seed-linkedin-token' }
		})
	]);

	// 3. Real compiled Lisp workflows
	const wfPassSource = `(ns workflow.publish-campaign-update
  (:require [runtara.core :as wf]))

(def config
  {:name "Publish campaign update"
   :description "Publishes a campaign summary for DACH."
   :durable true
   :inputs {:campaign {:type :string :default "Autumn Launch"}}})

(defn run [data]
  (let [_ ^{:id "step-log" :name "Log campaign"} (wf/log :info (str "Publishing " (:campaign data)))]
    {:published true :campaign (:campaign data)}))
`;

	const wfSearchAdsSource = `(ns workflow.pause-keywords-over-budget
  (:require [runtara.core :as wf]))

(def config
  {:name "Pause keywords over budget"
   :description "Checks search campaign spend and pauses ad groups above cap."
   :durable true
   :inputs {:campaign {:type :string :default "Lamp Sale"}}})

(defn run [data]
  (let [_ ^{:id "step-budget" :name "Check ad spend"} (wf/log :info (str "Checking budget for " (:campaign data)))]
    {:checked true :campaign (:campaign data)}))
`;

	const wfFailSource = `(ns workflow.reorder-low-stock
  (:require [runtara.core :as wf]))

(def config
  {:name "Reorder low stock"
   :description "Checks supplier availability and places a replenishment order."
   :durable true
   :state {:sku {:type :string} :status {:type :string}}
   :inputs {:sku {:type :string :default "SKU-4410"}
            :quantity {:type :number :default 25}}})

(defn run [data]
  (let [_ ^{:id "step-check" :name "Check inventory"} (wf/log :info (str "Checking stock for " (:sku data)))
        _ ^{:id "step-state" :name "Record reorder state"} (wf/set-state {:sku (:sku data) :status "reordering"})]
    (fail {:category :permanent
           :code "SUPPLIER_503"
           :message "Supplier API returned 503 Service Unavailable"})))
`;

	const wfControllableSource = `(ns workflow.process-vendor-bill
  (:require [runtara.core :as wf]))

(def config
  {:name "Process vendor bill"
   :description "Verifies and posts an incoming vendor bill."
   :durable true
   :inputs {:invoice {:type :string :default "INV-2026-01"}
            :slot {:type :string :default "a"}}})

(defn run [data]
  (let [_ ^{:id "step-receive" :name "Receive bill"} (wf/log :info (str "Received bill " (:invoice data)))
        signal (case (:slot data)
                 "b" ^{:id "step-verify-b" :name "Verify bill"} (wf/wait-for-signal
                       {:message (str "Confirm vendor bill " (:invoice data))
                        :timeout-ms 3600000
                        :action {:key "process_bill" :context {:invoice (:invoice data)}}
                        :response-schema {:outcome {:type :string :required true :enum ["ok" "fail"]}}})
                 "c" ^{:id "step-verify-c" :name "Verify bill"} (wf/wait-for-signal
                       {:message (str "Confirm vendor bill " (:invoice data))
                        :timeout-ms 3600000
                        :action {:key "process_bill" :context {:invoice (:invoice data)}}
                        :response-schema {:outcome {:type :string :required true :enum ["ok" "fail"]}}})
                 ^{:id "step-verify-a" :name "Verify bill"} (wf/wait-for-signal
                   {:message (str "Confirm vendor bill " (:invoice data))
                    :timeout-ms 3600000
                    :action {:key "process_bill" :context {:invoice (:invoice data)}}
                    :response-schema {:outcome {:type :string :required true :enum ["ok" "fail"]}}}))]
    (if (= (:outcome signal) "fail")
      (fail {:category :permanent :code "BILL_REJECTED" :message "Vendor bill rejected during verification"})
      (let [_ ^{:id "step-post" :name "Post bill"} (wf/log :info (str "Posted bill " (:invoice data)))]
        {:posted true :invoice (:invoice data)}))))
`;

	// Distinct step IDs per slot ensure distinct request_ids while sharing questionKey `<wfId>/approve_expense`.
	const waitBlock = (slotId: string) => `^{:id "${slotId}" :name "Ask finance"} (wf/wait-for-signal
                 {:message (:question data)
                  :timeout-ms 86400000
                  :action {:key "approve_expense"
                           :context {:vendor (:vendor data)
                                     :amount (:amount data)}}
                  :response-schema {:decision {:type :string
                                               :required true
                                               :label "Approve this expense?"
                                               :enum ["approve" "reject"]}}})`;

	const wfApprovalSource = `(ns workflow.approve-expense
  (:require [runtara.core :as wf]))

(def config
  {:name "Approve expense"
   :description "Asks finance to approve an expense before payout."
   :durable true
   :inputs {:vendor {:type :string :default "Lumen Supply"}
            :amount {:type :number :default 480}
            :slot {:type :string :default "a"}
            :question {:type :string :default "Approve expense for Lumen Supply?"}}})

(defn run [data]
  (let [_ ^{:id "step-prepare" :name "Prepare expense"} (wf/log :info (str "Preparing expense for " (:vendor data)))
        answer (case (:slot data)
                 "b" ${waitBlock('step-ask-b')}
                 "c" ${waitBlock('step-ask-c')}
                 "d" ${waitBlock('step-ask-d')}
                 "e" ${waitBlock('step-ask-e')}
                 ${waitBlock('step-ask-a')})
        _ ^{:id "step-record" :name "Record decision"} (wf/log :info (str "Decision: " (:decision answer)))]
    {:vendor (:vendor data) :decision (:decision answer)}))
`;

	const wfSlowSource = `(ns workflow.sync-warehouse-stock
  (:require [runtara.core :as wf]))

(def config
  {:name "Sync warehouse stock"
   :description "Waits for a warehouse batch window and syncs stock levels."
   :durable true
   :inputs {:warehouse {:type :string :default "Berlin-North"}}})

(defn run [data]
  (let [_ ^{:id "step-start" :name "Start sync"} (wf/log :info (str "Starting sync for " (:warehouse data)))
        _ ^{:id "step-delay" :name "Wait for batch"} (wf/delay 30000)
        _ ^{:id "step-finish" :name "Finish sync"} (wf/log :info "Sync finished")]
    {:synced true :warehouse (:warehouse data)}))
`;

	const wfChildSource = `(ns workflow.create-invoice
  (:require [runtara.core :as wf]))

(def config
  {:name "Create invoice"
   :description "Generates a customer invoice for a confirmed order."
   :durable true
   :inputs {:order_id {:type :string :default "ORD-1001"}}})

(defn run [data]
  (let [_ ^{:id "step-invoice" :name "Issue invoice"} (wf/log :info (str "Invoicing " (:order_id data)))]
    {:invoice_id (str "INV-" (:order_id data))}))
`;

	const wfWebhookSource = `(ns workflow.capture-inbound-lead
  (:require [runtara.core :as wf]))

(def config
  {:name "Capture inbound lead"
   :description "Records an inbound marketing lead from a webhook."
   :durable true
   :inputs {:email {:type :string :default "lead@example.com"}}})

(defn run [data]
  (let [_ ^{:id "step-capture" :name "Capture lead"} (wf/log :info (str "Lead received: " (:email data)))]
    {:captured true :email (:email data)}))
`;

	const wfStudioSource = `(ns workflow.order-fulfilment-flow
  (:require [runtara.core :as wf]))

(def config
  {:name "Order fulfilment flow"
   :description "Validates an order, branches by priority, and logs fulfilment."
   :durable true
   :inputs {:order_id {:type :string :default "ORD-2091"}
            :priority {:type :string :default "standard"}
            :total {:type :number :default 320}}})

(defn- format-summary [order-id total]
  (str "Order " order-id " ($" total ")"))

(defn run [data]
  (let [summary (format-summary (:order_id data) (:total data))
        _ ^{:id "step-start" :name "Log incoming order"} (wf/log :info summary)
        outcome (if (> (:total data) 100)
                  (let [a (future ^{:id "step-reserve" :name "Reserve inventory"} (wf/log :info "Reserve inventory"))
                        b (future ^{:id "step-notify" :name "Notify warehouse"} (wf/log :info "Notify warehouse"))]
                    {:reserved @a :notified @b})
                  (try
                    (fn [] ^{:id "step-fast" :name "Fast-track order"} (wf/log :info "Fast-track small order"))
                    (fn [err] ^{:id "step-fallback" :name "Handle fallback"} (wf/log :warning (str "Fallback: " err)))))]
    {:order_id (:order_id data) :summary summary :outcome outcome}))
`;

	const [
		wfPass,
		wfSearchAds,
		wfFail,
		wfControllable,
		wfApproval,
		wfSlow,
		wfChild,
		wfWebhook,
		wfStudio
	] = await Promise.all([
		createCompiledWorkflow({
			name: 'Publish campaign update',
			description: 'Publishes a campaign summary for DACH.',
			spaceId: content,
			tags: [dach],
			lispSource: wfPassSource
		}),
		createCompiledWorkflow({
			name: 'Pause keywords over budget',
			description: 'Checks search campaign spend and pauses ad groups above cap.',
			spaceId: search,
			tags: [dach],
			lispSource: wfSearchAdsSource
		}),
		createCompiledWorkflow({
			name: 'Reorder low stock',
			description: 'Checks supplier availability and places a replenishment order.',
			spaceId: inventory,
			tags: [dach],
			lispSource: wfFailSource
		}),
		createCompiledWorkflow({
			name: 'Process vendor bill',
			description: 'Verifies and posts an incoming vendor bill.',
			spaceId: vendorBills,
			tags: [dach],
			lispSource: wfControllableSource
		}),
		createCompiledWorkflow({
			name: 'Approve expense',
			description: 'Asks finance to approve an expense before payout.',
			spaceId: payables,
			tags: [emea],
			lispSource: wfApprovalSource
		}),
		createCompiledWorkflow({
			name: 'Sync warehouse stock',
			description: 'Waits for a warehouse batch window and syncs stock levels.',
			spaceId: operations,
			tags: [emea],
			lispSource: wfSlowSource
		}),
		createCompiledWorkflow({
			name: 'Create invoice',
			description: 'Generates a customer invoice for a confirmed order.',
			spaceId: finance,
			tags: [dach],
			lispSource: wfChildSource
		}),
		createCompiledWorkflow({
			name: 'Capture inbound lead',
			description: 'Records an inbound marketing lead from a webhook.',
			spaceId: marketing,
			tags: [dach],
			lispSource: wfWebhookSource
		}),
		createCompiledWorkflow({
			name: 'Order fulfilment flow',
			description: 'Validates an order, branches by priority, and logs fulfilment.',
			spaceId: inventory,
			tags: [emea],
			lispSource: wfStudioSource
		})
	]);

	// Add a daily schedule trigger to `wfFail` ("Reorder low stock") so workflow starts UI is populated
	// without firing on the top of every hour during E2E runs.
	await api('POST', '/api/runtime/triggers', {
		workflow_id: wfFail,
		trigger_type: 'CRON',
		active: true,
		single_instance: false,
		configuration: { expression: '0 4 * * *', timezone: 'Europe/Berlin' }
	});

	// Parent workflow starts `wfChild` as a real child execution via `control/start`
	const wfParentSource = `(ns workflow.confirm-order
  (:require [runtara.core :as wf]
            [control :as control]))

(def config
  {:name "Confirm order"
   :description "Confirms a sales order and hands invoicing off to Finance."
   :durable true
   :inputs {:order_id {:type :string :default "ORD-3001"}}})

(defn run [data]
  (let [_ ^{:id "step-confirm" :name "Confirm order"} (wf/log :info (str "Confirming " (:order_id data)))
        child ^{:id "step-create-invoice" :name "Create invoice"} (control/start {:workflowId "${wfChild}"
                              :parentClosePolicy "leave_running"
                              :inputs {:data {:order_id (:order_id data)} :variables {}}})]
    {:confirmed true :child child}))
`;
	const wfParent = await createCompiledWorkflow({
		name: 'Confirm order',
		description: 'Confirms a sales order and hands invoicing off to Finance.',
		spaceId: sales,
		tags: [dach],
		lispSource: wfParentSource
	});

	// 4. Execute initial seed runs so completed, failed, parent/child, labeled, and open decisions exist
	const labeledRunLabel = 'order-3001';
	const [completedId, failedId, parentId, approvalRun1, approvalRun2] = await Promise.all([
		executeWorkflow(wfPass, { campaign: 'Spring Outdoor Launch' }),
		executeWorkflow(wfFail, { sku: 'SKU-4410', quantity: 25 }),
		executeWorkflow(wfParent, { order_id: 'ORD-3001' }, { runLabel: labeledRunLabel }),
		executeWorkflow(wfApproval, {
			vendor: 'Lumen Supply',
			amount: 480,
			slot: 'a',
			question: 'Approve expense for Lumen Supply (€480)?'
		}),
		executeWorkflow(wfApproval, {
			vendor: 'Nordic Packaging',
			amount: 1250,
			slot: 'b',
			question: 'Approve expense for Nordic Packaging (€1,250)?'
		})
	]);

	await Promise.all([
		waitForRunStatus(completedId, 'completed'),
		waitForRunStatus(failedId, 'failed'),
		waitForRunStatus(parentId, 'completed'),
		waitForRunStatus(approvalRun1, ['suspended', 'waiting']),
		waitForRunStatus(approvalRun2, ['suspended', 'waiting'])
	]);

	// Look up the real child execution admitted by `parentId`'s `control/start` step
	const childId = await waitFor(
		'child execution started by parent',
		async () => {
			const res = await api<{ content: Array<{ id: string }> }>(
				'GET',
				`/api/runtime/executions?parentInstanceId=${encodeURIComponent(parentId)}`
			);
			return res.content?.[0]?.id ?? null;
		},
		20_000
	);
	await waitForRunStatus(childId, 'completed');

	// Look up open decisions created by the two approval runs (distinct IDs!)
	const openDecisions = await waitFor(
		'2 distinct open approval decisions',
		async () => {
			const res = await api<{
				items: Array<{ id: string; runId: string; questionKey: string }>;
			}>('POST', '/api/runtime/operations/requests/query', { for: 'all', status: 'open' });
			const matched = res.items.filter((d) => d.runId === approvalRun1 || d.runId === approvalRun2);
			const uniqueIds = new Set(matched.map((d) => d.id));
			return matched.length >= 2 && uniqueIds.size >= 2 ? matched : null;
		},
		15_000
	);

	// 5. Seed 2 API keys (one for MCP tests, one for revoke tests)
	const [mcpKey, extraKey] = await Promise.all([
		api<{ id: string; name: string; key: string }>('POST', '/api/runtime/api-keys', {
			name: 'E2E MCP key'
		}),
		api<{ id: string; name: string; key: string }>('POST', '/api/runtime/api-keys', {
			name: 'Staging CI key'
		})
	]);

	const manifest: SeedManifest = {
		apiBaseUrl: getApiBaseUrl(),
		tenantId: meInfo.org_id || 'e2e',
		topSpaceId: workspace.topSpaceId,
		me: {
			id: workspace.me.id,
			name: workspace.me.name,
			initials: workspace.me.initials,
			email: meInfo.email
		},
		dimensions: {
			teamId: teamDim.id,
			regionId: regionDim.id
		},
		spaces: {
			marketing,
			content,
			paid,
			search,
			social,
			sales,
			operations,
			inventory,
			finance,
			payables,
			vendorBills,
			support,
			emea,
			dach,
			uk,
			nordics,
			americas,
			apac
		},
		connections: {
			stripe,
			shopify,
			slack,
			hubspot,
			linkedin
		},
		workflows: {
			pass: wfPass,
			searchAds: wfSearchAds,
			fail: wfFail,
			controllable: wfControllable,
			approval: wfApproval,
			slow: wfSlow,
			child: wfChild,
			parent: wfParent,
			webhook: wfWebhook,
			studio: wfStudio
		},
		runs: {
			completedId,
			failedId,
			parentId,
			childId,
			approvalRunIds: [approvalRun1, approvalRun2],
			labeledRunLabel
		},
		decisions: {
			openIds: openDecisions.map((d) => d.id),
			actionKey: 'approve_expense',
			questionKey: openDecisions[0].questionKey
		},
		apiKeys: {
			mcp: { id: mcpKey.id, name: mcpKey.name, key: mcpKey.key },
			extra: { id: extraKey.id, name: extraKey.name, key: extraKey.key }
		}
	};

	writeFileSync(MANIFEST_PATH, JSON.stringify(manifest, null, 2) + '\n', 'utf8');
	return manifest;
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
	const reset = process.argv.includes('--reset');
	const t0 = Date.now();
	const manifest = await seedE2eStack({ reset });
	console.log(
		`Seeded E2E workspace "${manifest.tenantId}" in ${((Date.now() - t0) / 1000).toFixed(1)}s -> ${MANIFEST_PATH}`
	);
}
