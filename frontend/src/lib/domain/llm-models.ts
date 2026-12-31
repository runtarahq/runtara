import { core } from '#lib/api/client.js';
import type { ConnectionType, LlmModelInfo, LlmModelsCatalogResponse } from '#lib/api/types.js';

export type LlmProviderKey =
	'openai' | 'anthropic' | 'gemini' | 'bedrock' | 'mistral' | 'openai_compatible';

const PROVIDER_BY_TOKEN: Record<string, LlmProviderKey> = {
	openai: 'openai',
	openai_api_key: 'openai',
	anthropic: 'anthropic',
	anthropic_api_key: 'anthropic',
	gemini: 'gemini',
	gemini_api_key: 'gemini',
	'google gemini': 'gemini',
	bedrock: 'bedrock',
	aws_credentials: 'bedrock',
	'aws credentials': 'bedrock',
	bedrock_api_key: 'bedrock',
	'amazon bedrock api key': 'bedrock',
	'amazon bedrock': 'bedrock',
	mistral: 'mistral',
	mistral_api_key: 'mistral',
	'mistral ai': 'mistral',
	openai_compatible: 'openai_compatible',
	'openai-compatible api': 'openai_compatible',
	'openai compatible': 'openai_compatible'
};

const PROVIDER_LABELS: Record<LlmProviderKey, string> = {
	openai: 'OpenAI',
	anthropic: 'Anthropic',
	gemini: 'Google Gemini',
	bedrock: 'Amazon Bedrock',
	mistral: 'Mistral AI',
	openai_compatible: 'OpenAI-compatible API'
};

/** Maps a connection `app` / `integrationId` / display name to a canonical LLM provider key. */
export function providerForConnectionType(
	appOrIntegrationId: string | null | undefined,
	knownTypes?: readonly ConnectionType[]
): LlmProviderKey | null {
	const raw = appOrIntegrationId?.trim();
	if (!raw) return null;
	const norm = raw.toLowerCase();
	if (PROVIDER_BY_TOKEN[norm]) return PROVIDER_BY_TOKEN[norm];

	if (knownTypes?.length) {
		const matched = knownTypes.find(
			(t) =>
				t.integrationId.trim().toLowerCase() === norm || t.displayName.trim().toLowerCase() === norm
		);
		if (matched) {
			const idKey = PROVIDER_BY_TOKEN[matched.integrationId.trim().toLowerCase()];
			if (idKey) return idKey;
			const nameKey = PROVIDER_BY_TOKEN[matched.displayName.trim().toLowerCase()];
			if (nameKey) return nameKey;
		}
	}
	return null;
}

export function providerDisplayName(provider: string | null | undefined): string {
	if (!provider) return 'LLM';
	const key = providerForConnectionType(provider);
	if (key) return PROVIDER_LABELS[key];
	return provider;
}

export function isOpenAiCompatibleProvider(provider: string | null | undefined): boolean {
	return providerForConnectionType(provider) === 'openai_compatible';
}

const catalogCache = new Map<string, LlmModelsCatalogResponse>();
const inflightRequests = new Map<string, Promise<LlmModelsCatalogResponse>>();

function cacheKey(provider?: string | null): string {
	const norm = provider?.trim().toLowerCase() ?? '';
	if (!norm) return 'bedrock';
	return providerForConnectionType(norm) ?? norm;
}

export function getCachedLlmModels(provider?: string | null): LlmModelsCatalogResponse | null {
	return catalogCache.get(cacheKey(provider)) ?? null;
}

export function clearLlmModelsCache(): void {
	catalogCache.clear();
	inflightRequests.clear();
}

export async function loadLlmModels(provider?: string | null): Promise<LlmModelsCatalogResponse> {
	const key = cacheKey(provider);
	const cached = catalogCache.get(key);
	if (cached) return cached;

	const existing = inflightRequests.get(key);
	if (existing) return existing;

	const promise = core
		.llmModels(provider?.trim() || undefined)
		.then((res) => {
			catalogCache.set(key, res);
			return res;
		})
		.finally(() => {
			inflightRequests.delete(key);
		});

	inflightRequests.set(key, promise);
	return promise;
}

export function partitionLlmModels(
	models: readonly LlmModelInfo[],
	query = ''
): { recommended: LlmModelInfo[]; other: LlmModelInfo[] } {
	const q = query.trim().toLowerCase();
	const filtered = q
		? models.filter(
				(m) =>
					m.modelId.toLowerCase().includes(q) ||
					m.modelName.toLowerCase().includes(q) ||
					m.provider.toLowerCase().includes(q)
			)
		: [...models];

	const recommended: LlmModelInfo[] = [];
	const other: LlmModelInfo[] = [];
	for (const m of filtered) {
		if (m.recommendedForAiAgent) recommended.push(m);
		else other.push(m);
	}
	return { recommended, other };
}

export function modelCapabilitiesLine(model: LlmModelInfo | null | undefined): string {
	if (!model) return '';
	const parts: string[] = [];
	if (model.supportsToolUse) parts.push('tools');
	if (model.supportsStructuredOutput) parts.push('structured output');
	if (model.supportsSystemPrompt) parts.push('system prompt');
	if (model.inputModalities?.some((m) => m.toLowerCase() === 'image')) parts.push('vision');
	if (model.lifecycleStatus && model.lifecycleStatus.toLowerCase() !== 'active') {
		parts.push(model.lifecycleStatus.toLowerCase());
	}
	return parts.join(' · ');
}

export function modelBadgeList(model: LlmModelInfo): string[] {
	const badges: string[] = [];
	if (model.supportsToolUse) badges.push('tools');
	if (model.supportsStructuredOutput) badges.push('structured');
	if (model.inputModalities?.some((m) => m.toLowerCase() === 'image')) badges.push('vision');
	return badges;
}

function inferModelProviderByPrefix(modelId: string): LlmProviderKey | null {
	const id = modelId.trim().toLowerCase();
	if (!id) return null;
	if (/^(gpt-|o1(?:$|[-.])|o3(?:$|[-.])|o4(?:$|[-.])|chatgpt-)/.test(id)) return 'openai';
	if (/^claude-/.test(id)) return 'anthropic';
	if (/^gemini-/.test(id)) return 'gemini';
	if (/^(mistral-|codestral-|pixtral-|ministral-|magistral-)/.test(id)) return 'mistral';
	if (/^(?:us\.|eu\.|global\.|apac\.)?(?:anthropic|amazon|meta|cohere|ai21)\./.test(id)) {
		return 'bedrock';
	}
	return null;
}

export interface ModelProviderMismatch {
	expectedProvider: LlmProviderKey;
	expectedProviderName: string;
	selectedProvider: LlmProviderKey;
	selectedProviderName: string;
}

/**
 * Checks whether a literal `modelId` belongs to a different provider than `selectedProvider`.
 */
export function detectModelProviderMismatch(
	modelId: string | null | undefined,
	selectedProviderRaw: string | null | undefined,
	activeModels?: readonly LlmModelInfo[]
): ModelProviderMismatch | null {
	const trimmed = modelId?.trim();
	const selectedProvider = providerForConnectionType(selectedProviderRaw);
	if (!trimmed || !selectedProvider || selectedProvider === 'openai_compatible') return null;

	if (activeModels?.some((m) => m.modelId === trimmed)) return null;
	const cachedForSelected = catalogCache.get(selectedProvider);
	if (cachedForSelected?.models.some((m) => m.modelId === trimmed)) return null;

	// Check any other cached provider catalog first.
	for (const [key, cat] of catalogCache.entries()) {
		if (key === selectedProvider) continue;
		if (cat.models.some((m) => m.modelId === trimmed)) {
			const expected = providerForConnectionType(key);
			if (expected && expected !== selectedProvider) {
				return {
					expectedProvider: expected,
					expectedProviderName: PROVIDER_LABELS[expected],
					selectedProvider,
					selectedProviderName: PROVIDER_LABELS[selectedProvider]
				};
			}
		}
	}

	const guessed = inferModelProviderByPrefix(trimmed);
	if (guessed && guessed !== selectedProvider) {
		return {
			expectedProvider: guessed,
			expectedProviderName: PROVIDER_LABELS[guessed],
			selectedProvider,
			selectedProviderName: PROVIDER_LABELS[selectedProvider]
		};
	}

	return null;
}
