// Setup copy (04), kept in one place so pages and tests agree.
import type { Component } from 'svelte';
import type { AiTool, HelpArea, MemberRole, Structure } from '#lib/api/types.js';
import ArrowLeftRight from '@lucide/svelte/icons/arrow-left-right';
import BadgeCheck from '@lucide/svelte/icons/badge-check';
import FileText from '@lucide/svelte/icons/file-text';
import Inbox from '@lucide/svelte/icons/inbox';
import MessageSquarePlus from '@lucide/svelte/icons/message-square-plus';
import Package from '@lucide/svelte/icons/package';
import { siClaude, siGooglegemini, siMistralai, siModelcontextprotocol } from 'simple-icons';
import { OPENAI_BLOSSOM, XAI_SYMBOL, type BrandMark } from './brand-marks';

/** A tile's picture: a line icon, or a brand's own mark (path in a 24×24 box, and its colour). */
export type TileIcon = Component | BrandMark;

export const AREAS: { key: HelpArea; name: string; line: string; icon: TileIcon }[] = [
	{ key: 'orders', name: 'Order handling', line: 'Route and release orders.', icon: Package },
	{ key: 'documents', name: 'Documents', line: 'Read invoices and forms.', icon: FileText },
	{
		key: 'reconciliation',
		name: 'Reconciliation',
		line: 'Match payments to books.',
		icon: ArrowLeftRight
	},
	{ key: 'approvals', name: 'Approvals', line: 'Ask before money moves.', icon: BadgeCheck },
	{ key: 'support', name: 'Support triage', line: 'Sort and route requests.', icon: Inbox },
	{ key: 'other', name: 'Something else', line: 'Tell us in a sentence.', icon: MessageSquarePlus }
];

// Every row says the same kind of thing: examples of the spaces it makes.
export const STRUCTURES: { key: Structure; name: string; line: string }[] = [
	{ key: 'team', name: 'By team', line: 'Sales, Operations, Finance…' },
	{ key: 'region', name: 'By region or country', line: 'DACH, Nordics, UK, Americas…' },
	{ key: 'team_region', name: 'By team and region', line: 'Sales in DACH, all of the Nordics…' },
	{ key: 'client', name: 'By client or brand', line: 'Acme Corp, Globex, your own brands…' },
	{ key: 'clean', name: 'Start clean', line: 'One space; add structure later.' }
];

/** Setup's stages, named in its progress bar, and the pages each covers. */
export const STAGES: { label: string; pages: number[] }[] = [
	{ label: 'Goals', pages: [1] },
	{ label: 'Company', pages: [3] },
	{ label: 'Spaces', pages: [4, 5] },
	{ label: 'Team', pages: [6] },
	{ label: 'Your AI tools', pages: [7] }
];

const mark = (i: { path: string; hex: string; title: string }): BrandMark => ({
	path: i.path,
	hex: `#${i.hex}`,
	title: i.title,
	viewBox: '0 0 24 24'
});

// Each tool by its maker's own mark: from simple-icons (CC0), or from the maker's brand page.
export const TOOLS: { key: AiTool; name: string; maker: string; icon: TileIcon }[] = [
	{ key: 'claude', name: 'Claude', maker: 'by Anthropic', icon: mark(siClaude) },
	{ key: 'chatgpt', name: 'ChatGPT', maker: 'by OpenAI', icon: OPENAI_BLOSSOM },
	{ key: 'grok', name: 'Grok', maker: 'by xAI', icon: XAI_SYMBOL },
	{ key: 'mistral', name: 'Mistral', maker: 'by Mistral AI', icon: mark(siMistralai) },
	{ key: 'gemini', name: 'Gemini', maker: 'by Google', icon: mark(siGooglegemini) },
	{
		key: 'other',
		name: 'Other',
		maker: 'Any connected AI app',
		icon: mark(siModelcontextprotocol)
	}
];

export function toolName(t: AiTool): string {
	return TOOLS.find((x) => x.key === t)?.name ?? 'your AI tool';
}

/** Where to paste the address. The exact in-tool path per vendor must be verified before shipping (04). */
export function connectHow(t: AiTool): string {
	if (t === 'other')
		return 'In your AI assistant, add a custom connector (MCP server) and paste this address.';
	return `In ${toolName(t)}, open Settings › Connectors, add a custom connector and paste this address.`;
}

export const INVITE_ROLES: { id: MemberRole; name: string; help: string }[] = [
	{ id: 'member', name: 'Member', help: 'Builds, runs and answers.' },
	{ id: 'viewer', name: 'Viewer', help: 'Sees everything, changes nothing.' },
	{ id: 'admin', name: 'Admin', help: 'Everything, including people and keys.' },
	{ id: 'owner', name: 'Owner', help: 'Everything, and the workspace itself.' }
];

export function roleName(r: string): string {
	return INVITE_ROLES.find((x) => x.id === r)?.name ?? r;
}

export function inviteInitials(name: string | null, email: string): string {
	return (name ?? email)
		.split(/[\s.@]+/)
		.filter(Boolean)
		.slice(0, 2)
		.map((w) => w[0])
		.join('')
		.toUpperCase();
}

/** The addresses typed, each once (case does not make another address). */
export function parseInviteTokens(raw: string): string[] {
	const seen = new Set<string>();
	const out: string[] = [];
	for (const t of raw.split(/[\s,;]+/)) {
		const e = t.trim();
		if (!e || seen.has(e.toLowerCase())) continue;
		seen.add(e.toLowerCase());
		out.push(e);
	}
	return out;
}

/** Looks like an email address (the server has the last word). */
export function looksLikeEmail(s: string): boolean {
	return /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(s);
}
