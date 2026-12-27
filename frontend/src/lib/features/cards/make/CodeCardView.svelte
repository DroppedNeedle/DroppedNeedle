<!--
	A Code card being made or edited, pushed into the Add widgets sheet.
	New, it starts split in two equal halves: With an agent (the skill to
	copy, then a paste or a dropped file) and Write by hand (a starter and
	Start coding). Once there is code, the live proof runs it with real
	data beside three tabs: Code (the editor, Run, Replace from paste),
	Trust (the receipt, Copy for agent) and Console. A paste opens on
	Trust, a starter on Code. The sheet's bar carries the status line and
	the one main button: Add to Home, or Save card for an edit. A card
	changed elsewhere since it opened is never overwritten: the bar says so
	and offers Reload.
-->
<script lang="ts">
	import { onDestroy, untrack } from 'svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Tabs from '$lib/ui/Tabs.svelte';
	import Button from '$lib/ui/Button.svelte';
	import { ClipboardPaste, Copy, RotateCw } from 'lucide-svelte';
	import { cardConsole } from '../console/log.svelte';
	import type {
		CardCapabilities,
		CreateCustomCardRequest,
		CustomCardDetail,
		CustomCardScope,
		UpdateCustomCardRequest
	} from '../queries/cards.svelte';
	import { parseCodeCardManifest } from '../runtime/manifest';
	import { createCardEditorLifecycle } from '../state/editorLifecycle.svelte';
	import AgentSkillTicket from './AgentSkillTicket.svelte';
	import CardConsole from './CardConsole.svelte';
	import CodeProofPlate from './CodeProofPlate.svelte';
	import CodeSource from './CodeSource.svelte';
	import HandStarterPanel from './HandStarterPanel.svelte';
	import Proof from './Proof.svelte';
	import TrustReceipt from './TrustReceipt.svelte';
	import { buildAgentBundle, buildAgentSkill, skillSize, type SkillNamedFeed } from './agentSkill';
	import { skillRoutes, type CardRouteState } from '../state/sources';
	import { copyText, readClipboard } from './clipboard';
	import {
		CARD_MAX_BYTES,
		cardBytes,
		extractCardHtml,
		lintCardCode,
		lintLine,
		pastedLine
	} from './paste';
	import { PROOF_WIDTH_SHORT, fitView, themeOfPage, type ProofView } from './proof';
	import { receiptLines, receiptSections } from './receipt';
	import type { SheetBar } from '../state/sheetBar.svelte';
	import { starterById, type StarterId } from './starters';
	import {
		NEW_CARD_TITLE,
		OVER_LINE,
		RELOADED_LINE,
		copiedBundleLine,
		copiedErrorsLine,
		errorsForAgent,
		ranLine
	} from './copy';
	import './codeCard.css';

	interface Props {
		bar: SheetBar;
		/** The card to edit; a new card when unset. */
		cardId?: string | null;
		/** Where a new card is kept: the person's own, or the house's while arranging it. */
		scope: CustomCardScope;
		/** Spots this card has on the board being arranged. */
		spots?: number;
		/** Why the board cannot take one more code card, or nothing when it can. */
		placeBlocked?: string;
		/** Plugin routes offered to cards, as this viewer sees them. */
		pluginRoutes?: readonly CardRouteState[];
		/** Named feeds this viewer may read. */
		namedFeeds?: readonly SkillNamedFeed[];
		/** The page's content-security policy is on; without it no card runs. */
		cspEnforced?: boolean;
		/** The status line an edit opens with, in place of the usual one. */
		opened?: string;
		/** A card was saved: new (`made`), or an edit. */
		onsaved: (card: CustomCardDetail, made: boolean) => void;
	}

	let {
		bar,
		cardId = null,
		scope,
		spots = 0,
		placeBlocked = '',
		pluginRoutes = [],
		namedFeeds = [],
		cspEnforced = false,
		opened = '',
		onsaved
	}: Props = $props();

	const EMPTY_CAPS: CardCapabilities = {
		reads: [],
		does: [],
		storage: false,
		plugins: [],
		feeds: [],
		settings: [],
		sizes: [],
		rows: []
	};

	const initialCardId = untrack(() => cardId);

	let tab = $state<'code' | 'trust' | 'console'>('code');
	let code = $state('');
	let runHtml = $state('');
	let savedCode = $state('');
	let status = $state(
		initialCardId ? 'Opening the card.' : 'Pick a way to start: with an agent, or by hand.'
	);
	let proofPlate = $state<CodeProofPlate | null>(null);
	let view = $state<ProofView>({
		width: 'half',
		rows: 1,
		phone: typeof window !== 'undefined' && window.innerWidth < 768,
		theme: themeOfPage()
	});

	const running = $derived(parseCodeCardManifest(runHtml));
	const current = $derived(parseCodeCardManifest(code));
	const caps = $derived(running.ok ? running.manifest.capabilities : EMPTY_CAPS);
	const bytes = $derived(cardBytes(code));
	const dirty = $derived(code !== savedCode);
	const liveCaps = $derived(current.ok ? current.manifest.capabilities : EMPTY_CAPS);

	const lifecycle = createCardEditorLifecycle({
		getBar: () => bar,
		kind: 'code',
		draftPrefix: 'draft',
		initialCardId,
		getScope: () => scope,
		getDirty: () => dirty,
		getBlockedLine: () => blockedLine,
		getPlaceBlocked: () => placeBlocked,
		getIdleStatus: () => status,
		onSeed: (loaded, first) => {
			if (loaded.definition.kind !== 'code') return;
			const html = loaded.definition.html;
			code = html;
			savedCode = html;
			if (first) tab = loaded.source_kind === 'imported' ? 'trust' : 'code';
			run(first ? '' : RELOADED_LINE, first);
			if (first) {
				view = fitView(
					{ ...view, width: loaded.default_width, rows: loaded.default_rows },
					caps.sizes,
					caps.rows
				);
				status =
					opened ||
					(spots > 1
						? `Changes show in ${spots} spots.`
						: `Editing ${loaded.title}. Run with Cmd+Enter.`);
			}
		},
		onSave: save
	});

	const editing = initialCardId;
	const consoleId = editing ?? lifecycle.draftId;

	const skill = $derived(
		buildAgentSkill({ pluginRoutes: skillRoutes(pluginRoutes, authStore.isAdmin), namedFeeds })
	);
	const title = $derived(
		running.ok ? running.manifest.name : (lifecycle.summary?.title ?? NEW_CARD_TITLE)
	);
	// errors and the bridge's refusals: both are what a person or an agent fixes
	const problems = $derived(
		cardConsole.lines(consoleId).filter((line) => line.level !== 'log').length
	);
	const receiptContext = $derived({
		isAdmin: authStore.isAdmin,
		house: lifecycle.cardScope === 'house',
		pluginRoutes,
		namedFeeds
	});
	const sizeLine = $derived(
		`${view.phone ? 'Phone' : PROOF_WIDTH_SHORT[view.width]} · ${view.rows} ${view.rows === 1 ? 'row' : 'rows'}`
	);
	const blockedLine = $derived.by(() => {
		if (lifecycle.stage !== 'live') return '';
		if (!current.ok) return current.message;
		if (bytes > CARD_MAX_BYTES) return OVER_LINE;
		return '';
	});

	/**
	 * Runs the code in the proof: checks the manifest and the code, then
	 * boots it again. Opening a card keeps what its Console already holds,
	 * such as the errors it logged on Home.
	 */
	function run(line?: string, keepConsole = false) {
		if (!keepConsole) cardConsole.clear(consoleId);
		const parsed = parseCodeCardManifest(code);
		const problems = lintCardCode(code);
		for (const problem of problems) cardConsole.error(consoleId, lintLine(problem));
		if (!parsed.ok) cardConsole.error(consoleId, parsed.message);
		const unchanged = runHtml === code;
		runHtml = code;
		if (unchanged) proofPlate?.reload();
		if (parsed.ok) {
			view = fitView(view, parsed.manifest.capabilities.sizes, parsed.manifest.capabilities.rows);
		}
		const count = problems.length + (parsed.ok ? 0 : 1);
		if (line !== undefined && line !== '') status = line;
		else if (line === undefined) {
			status = ranLine(parsed.ok ? parsed.manifest.name : null, count);
		}
	}

	function takePaste(raw: string, replace: boolean) {
		const found = extractCardHtml(raw);
		if (!found.ok) {
			status = found.message;
			return;
		}
		code = found.html;
		lifecycle.stage = 'live';
		if (!replace) tab = 'trust';
		run(pastedLine(found.leftOut, replace));
	}

	async function pasteFromClipboard(replace: boolean) {
		const text = await readClipboard();
		if (text === null) {
			status = replace
				? 'Your browser keeps the clipboard from this page. Paste over the code in the editor.'
				: 'Press Ctrl+V or Cmd+V to paste here.';
			return;
		}
		takePaste(text, replace);
	}

	function startCoding(id: StarterId) {
		const starter = starterById(id);
		code = starter.code;
		lifecycle.stage = 'live';
		tab = 'code';
		run(`Started from ${starter.label}. Edit, then Run (Cmd+Enter).`);
	}

	async function copySkill(): Promise<boolean> {
		const done = await copyText(skill);
		status = done
			? `Agent skill copied (${skillSize(skill)}). Paste it into your coding agent.`
			: "Couldn't reach the clipboard. The skill is open under What's in it.";
		return done;
	}

	function errorLines(): string[] {
		return cardConsole
			.lines(consoleId)
			.filter((line) => line.level !== 'log')
			.map((line) => (line.level === 'warn' ? `Refused: ${line.message}` : line.message));
	}

	async function copyForAgent() {
		const failures = errorLines();
		const bundle = buildAgentBundle({
			skill,
			code,
			errors: failures,
			size: sizeLine,
			receipt: receiptLines(receiptSections(liveCaps, receiptContext))
		});
		const kb = (bytes / 1024).toFixed(1);
		status = (await copyText(bundle))
			? copiedBundleLine(kb, sizeLine, failures.length)
			: "Couldn't reach the clipboard. Copy the code from the Code tab.";
	}

	async function copyErrors() {
		const failures = errorLines().slice(-20);
		status = (await copyText(errorsForAgent(failures, code)))
			? copiedErrorsLine(failures.length)
			: "Couldn't reach the clipboard.";
	}

	/** The card's fields from its manifest, as both a new card and an edit send them. */
	function cardFields() {
		if (!current.ok) return null;
		const manifest = current.manifest;
		return {
			title: manifest.name,
			description: manifest.description,
			stock: manifest.stock,
			default_width: manifest.default_width,
			default_rows: manifest.default_rows,
			definition: { kind: 'code' as const, html: code }
		};
	}

	async function save() {
		if (code !== runHtml) run();
		const fields = cardFields();
		if (!fields) return;
		try {
			if (!editing) {
				const body: CreateCustomCardRequest = { ...fields, kind: 'code', source_kind: 'authored' };
				const made = await lifecycle.createCard(body);
				onsaved(made, true);
				return;
			}
			// an edit names no kind or source: the server refuses fields it does not take
			const changes: UpdateCustomCardRequest = {
				...fields,
				expected_revision: lifecycle.revision
			};
			const saved = await lifecycle.updateCard(editing, changes);
			lifecycle.markSaved(saved);
			savedCode = code;
			status = spots > 1 ? `Saved. Changes show in ${spots} spots.` : 'Saved.';
			onsaved(saved, false);
		} catch (error) {
			const message = lifecycle.handleSaveError(error, "Couldn't save the card. Try again.");
			if (message) status = message;
		}
	}

	onDestroy(() => {
		if (!editing) cardConsole.clear(lifecycle.draftId);
	});

	const tabs = $derived([
		{ id: 'code' as const, label: 'Code' },
		{ id: 'trust' as const, label: 'Trust' },
		{ id: 'console' as const, label: `Console (${problems})` }
	]);
</script>

<svelte:window
	onpaste={(event) => {
		if (lifecycle.stage !== 'start') return;
		const text = event.clipboardData?.getData('text/plain');
		if (!text) return;
		event.preventDefault();
		takePaste(text, false);
	}}
/>

{#if lifecycle.stage === 'opening' && lifecycle.openProblem}
	<Card variant="bordered" padding="md">
		{#if lifecycle.openProblem === 'missing'}
			<p class="text-sm font-semibold">This card is gone</p>
			<p class="mt-1 text-sm text-muted">It may have been deleted elsewhere.</p>
		{:else}
			<p class="text-sm font-semibold">Couldn't open this card</p>
			<p class="mt-1 text-sm text-muted">The server didn't answer with it.</p>
			<div class="mt-3">
				<Button variant="outline" size="sm" icon={RotateCw} onclick={lifecycle.retryOpen}>
					Retry
				</Button>
			</div>
		{/if}
	</Card>
{:else if lifecycle.stage === 'opening'}
	<div
		class="dn-cc-opening skeleton"
		role="status"
		aria-busy="true"
		aria-label="Opening the card"
	></div>
{:else if lifecycle.stage === 'start'}
	<div class="dn-cc-start">
		<AgentSkillTicket
			{skill}
			oncopy={copySkill}
			onpaste={() => void pasteFromClipboard(false)}
			ontext={(text) => takePaste(text, false)}
			onrefuse={(message) => (status = message)}
		/>
		<HandStarterPanel onstart={startCoding} />
	</div>
{:else}
	<div class="dn-cc-live">
		<div class="dn-cc-live__proof">
			<Proof bind:view sizes={caps.sizes} rows={caps.rows} fill>
				{#snippet plate(box, shown)}
					{#if running.ok}
						<CodeProofPlate
							bind:this={proofPlate}
							cardId={consoleId}
							draft={!editing}
							{title}
							html={runHtml}
							stock={running.manifest.stock}
							capabilities={caps}
							{cspEnforced}
							{box}
							view={shown}
						/>
					{:else if runHtml}
						<div class="dn-cc-plate-note" role="status">
							<p class="dn-cc-plate-note__title">This card can't run yet</p>
							<p>{running.message}</p>
						</div>
					{/if}
				{/snippet}
				{#snippet foot(box)}
					dn.size w {box.w} · h {box.h} · {box.look}
				{/snippet}
			</Proof>
		</div>
		<div class="dn-cc-pane">
			<Tabs
				{tabs}
				selected={tab}
				onselect={(next) => (tab = next)}
				label="Code card"
				idPrefix="code-card"
				look="caps"
				class="dn-cc-tabs"
				panelClass="dn-cc-pane__panel"
			>
				<div class="dn-cc-pane__body">
					{#if tab === 'code'}
						<CodeSource
							bind:value={code}
							onrun={() => run()}
							onreplace={() => void pasteFromClipboard(true)}
						/>
					{:else if tab === 'trust'}
						{#if current.ok}
							<TrustReceipt
								title={current.manifest.name}
								size="{(bytes / 1024).toFixed(1)} KB"
								capabilities={liveCaps}
								context={receiptContext}
							/>
						{:else}
							<Card variant="bordered" padding="md">
								<p class="text-sm font-semibold">Nothing to read yet</p>
								<p class="mt-1 text-sm text-muted">{current.message}</p>
							</Card>
						{/if}
						<div class="dn-cc-pane__acts">
							<Button variant="outline" size="sm" icon={Copy} onclick={copyForAgent}>
								Copy for agent
							</Button>
							<Button
								variant="outline"
								size="sm"
								icon={ClipboardPaste}
								onclick={() => void pasteFromClipboard(true)}
							>
								Replace from paste
							</Button>
						</div>
						<p class="text-sm text-muted">
							Copy for agent bundles the skill, this code, its errors and its size.
						</p>
					{:else}
						<CardConsole cardId={consoleId} oncopy={copyErrors} />
					{/if}
				</div>
			</Tabs>
		</div>
	</div>
{/if}

<style>
	.dn-cc-start {
		display: grid;
		gap: 1rem;
		min-width: 0;
		flex: 1 1 auto;
		min-height: 0;
		overflow-y: auto;
		align-content: start;
	}
	.dn-cc-opening {
		min-height: 20rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box, 0.75rem);
		background-color: var(--dn-mat);
	}
	.dn-cc-live {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 1.25rem;
		align-items: start;
		min-width: 0;
		max-width: 100%;
	}
	.dn-cc-live__proof {
		display: flex;
		flex-direction: column;
		min-width: 0;
		min-height: 0;
	}
	@media (min-width: 768px) {
		.dn-cc-start {
			grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
		}
	}
	@media (min-width: 1024px) {
		.dn-cc-live {
			grid-template-columns: minmax(0, 1fr) minmax(0, 1.15fr);
			align-items: stretch;
			flex: 1 1 auto;
			min-height: 0;
		}
		.dn-cc-pane {
			min-height: 0;
		}
	}
	.dn-cc-pane {
		display: flex;
		flex-direction: column;
		min-width: 0;
		max-width: 100%;
		overflow: hidden;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box, 0.75rem);
		background: var(--color-base-100);
	}
	.dn-cc-pane :global(.dn-cc-tabs) {
		padding-inline: 0.875rem;
		flex-shrink: 0;
	}
	.dn-cc-pane :global(.dn-cc-pane__panel) {
		flex: 1 1 auto;
		min-height: 0;
		min-width: 0;
		overflow-y: auto;
		overflow-x: hidden;
	}
	.dn-cc-pane__body {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.75rem;
		min-width: 0;
		padding: 0.875rem;
		border-top: 1px solid var(--dn-line);
	}
	.dn-cc-pane__acts {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
	}
	.dn-cc-plate-note {
		display: grid;
		align-content: center;
		gap: 0.5rem;
		height: 100%;
		padding: 1.25rem;
		font-size: 0.875rem;
		color: var(--dn-muted);
	}
	.dn-cc-plate-note p {
		margin: 0;
	}
	.dn-cc-plate-note__title {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-title);
	}
</style>
