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
	import { ApiError } from '$lib/api/errors';
	import { applyEffects, cardsChanged, houseCardsChanged } from '$lib/queries/effects';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Tabs from '$lib/ui/Tabs.svelte';
	import Button from '$lib/ui/Button.svelte';
	import { ClipboardPaste, Copy, RotateCw } from 'lucide-svelte';
	import { cardConsole } from '../console/log.svelte';
	import {
		createCreateCardMutation,
		createCreateHouseCardMutation,
		createUpdateCardMutation,
		createUpdateHouseCardMutation,
		getCardQuery,
		getMyCardsQuery,
		type CardCapabilities,
		type CreateCustomCardRequest,
		type CustomCardDetail,
		type CustomCardScope,
		type UpdateCustomCardRequest
	} from '../queries/cards.svelte';
	import { parseCodeCardManifest } from '../runtime/manifest';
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
		GONE_LINE,
		NEW_CARD_TITLE,
		OPEN_FAILED_LINE,
		OVER_LINE,
		RELOADED_LINE,
		SAVE_CARD,
		STALE_LINE,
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

	const editing = untrack(() => cardId);
	const draftId = `draft-${randomPart()}`;
	const consoleId = editing ?? draftId;

	let stage = $state<'start' | 'opening' | 'live'>(editing ? 'opening' : 'start');
	let tab = $state<'code' | 'trust' | 'console'>('code');
	let code = $state('');
	let runHtml = $state('');
	let savedCode = $state('');
	let revision = $state(0);
	let status = $state(
		editing ? 'Opening the card.' : 'Pick a way to start: with an agent, or by hand.'
	);
	let stale = $state(false);
	let reseed = false;
	let seededHash = '';
	let proofPlate = $state<CodeProofPlate | null>(null);
	let view = $state<ProofView>({
		width: 'half',
		rows: 1,
		phone: typeof window !== 'undefined' && window.innerWidth < 768,
		theme: themeOfPage()
	});

	const create = createCreateCardMutation();
	const createHouse = createCreateHouseCardMutation();
	const update = createUpdateCardMutation();
	const updateHouse = createUpdateHouseCardMutation();
	const saving = $derived(
		create.isPending || createHouse.isPending || update.isPending || updateHouse.isPending
	);

	const library = getMyCardsQuery(
		() => 'all',
		() => Boolean(editing)
	);
	const summary = $derived(library.data?.items.find((item) => item.id === editing));
	const detail = getCardQuery(
		() => editing,
		() => summary?.content_hash
	);
	const cardScope = $derived<CustomCardScope>(summary?.scope ?? scope);

	const skill = $derived(
		buildAgentSkill({ pluginRoutes: skillRoutes(pluginRoutes, authStore.isAdmin), namedFeeds })
	);
	const running = $derived(parseCodeCardManifest(runHtml));
	const current = $derived(parseCodeCardManifest(code));
	const caps = $derived(running.ok ? running.manifest.capabilities : EMPTY_CAPS);
	const title = $derived(running.ok ? running.manifest.name : (summary?.title ?? NEW_CARD_TITLE));
	const bytes = $derived(cardBytes(code));
	// errors and the bridge's refusals: both are what a person or an agent fixes
	const problems = $derived(
		cardConsole.lines(consoleId).filter((line) => line.level !== 'log').length
	);
	const dirty = $derived(code !== savedCode);
	const liveCaps = $derived(current.ok ? current.manifest.capabilities : EMPTY_CAPS);
	/** Why an edit cannot open: the card is gone, or it could not be read. */
	const openProblem = $derived.by(() => {
		if (!editing || stage !== 'opening') return null;
		if (library.isError || detail.isError) return 'failed';
		if (library.isSuccess && !summary) return 'missing';
		return null;
	});
	const receiptContext = $derived({
		isAdmin: authStore.isAdmin,
		house: cardScope === 'house',
		pluginRoutes,
		namedFeeds
	});
	const sizeLine = $derived(
		`${view.phone ? 'Phone' : PROOF_WIDTH_SHORT[view.width]} · ${view.rows} ${view.rows === 1 ? 'row' : 'rows'}`
	);

	function randomPart(): string {
		const bytes = new Uint8Array(6);
		crypto.getRandomValues(bytes);
		return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
	}

	// An edit opens on the card as saved; a reload after a refused save
	// takes the newer copy over what was typed.
	$effect(() => {
		const loaded = detail.data;
		if (!loaded || loaded.definition.kind !== 'code') return;
		const html = loaded.definition.html;
		untrack(() => {
			if (loaded.content_hash === seededHash) return;
			if (seededHash && dirty && !reseed) return;
			const first = seededHash === '';
			seededHash = loaded.content_hash;
			reseed = false;
			stale = false;
			code = html;
			savedCode = html;
			revision = loaded.revision;
			stage = 'live';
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
		});
	});

	function retryOpen() {
		void library.refetch();
		if (summary) void detail.refetch();
	}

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
		stage = 'live';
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
		stage = 'live';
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
				const made =
					scope === 'house' ? await createHouse.mutateAsync(body) : await create.mutateAsync(body);
				onsaved(made, true);
				return;
			}
			// an edit names no kind or source: the server refuses fields it does not take
			const changes: UpdateCustomCardRequest = { ...fields, expected_revision: revision };
			const saved =
				cardScope === 'house'
					? await updateHouse.mutateAsync({ cardId: editing, body: changes })
					: await update.mutateAsync({ cardId: editing, body: changes });
			seededHash = saved.content_hash;
			savedCode = code;
			revision = saved.revision;
			status = spots > 1 ? `Saved. Changes show in ${spots} spots.` : 'Saved.';
			onsaved(saved, false);
		} catch (error) {
			if (error instanceof ApiError && error.status === 409) {
				stale = true;
				return;
			}
			status =
				error instanceof ApiError && error.status < 500
					? error.message
					: "Couldn't save the card. Try again.";
		}
	}

	async function reloadCard() {
		reseed = true;
		await applyEffects(
			cardScope === 'house' ? houseCardsChanged() : cardsChanged(authStore.user?.id)
		);
	}

	const blockedLine = $derived.by(() => {
		if (stage !== 'live') return '';
		if (!current.ok) return current.message;
		if (bytes > CARD_MAX_BYTES) return OVER_LINE;
		return '';
	});

	$effect(() => {
		const label = editing
			? SAVE_CARD
			: placeBlocked
				? scope === 'house'
					? 'Save to House cards'
					: 'Save to My cards'
				: scope === 'house'
					? 'Add to house layout'
					: 'Add to Home';
		bar.label = label;
		bar.status = stale
			? STALE_LINE
			: blockedLine && stage === 'live'
				? blockedLine
				: !editing && placeBlocked && stage === 'live'
					? `${placeBlocked} It stays in ${scope === 'house' ? 'House cards' : 'My cards'}.`
					: openProblem === 'missing'
						? GONE_LINE
						: openProblem === 'failed'
							? OPEN_FAILED_LINE
							: status;
		bar.disabled =
			stage !== 'live' || Boolean(blockedLine) || saving || stale || Boolean(editing && !dirty);
		bar.busy = saving;
		bar.quiet = stage !== 'live';
		bar.reload = stale ? reloadCard : null;
		// pasted or typed code that is not saved yet asks before it is left
		bar.dirty = stage === 'live' && dirty;
		bar.run = save;
	});

	onDestroy(() => {
		if (!editing) cardConsole.clear(draftId);
	});

	const tabs = $derived([
		{ id: 'code' as const, label: 'Code' },
		{ id: 'trust' as const, label: 'Trust' },
		{ id: 'console' as const, label: `Console (${problems})` }
	]);
</script>

<svelte:window
	onpaste={(event) => {
		if (stage !== 'start') return;
		const text = event.clipboardData?.getData('text/plain');
		if (!text) return;
		event.preventDefault();
		takePaste(text, false);
	}}
/>

{#if stage === 'opening' && openProblem}
	<Card variant="bordered" padding="md">
		{#if openProblem === 'missing'}
			<p class="text-sm font-semibold">This card is gone</p>
			<p class="mt-1 text-sm text-muted">It may have been deleted elsewhere.</p>
		{:else}
			<p class="text-sm font-semibold">Couldn't open this card</p>
			<p class="mt-1 text-sm text-muted">The server didn't answer with it.</p>
			<div class="mt-3">
				<Button variant="outline" size="sm" icon={RotateCw} onclick={retryOpen}>Retry</Button>
			</div>
		{/if}
	</Card>
{:else if stage === 'opening'}
	<div class="dn-cc-opening" aria-busy="true" aria-label="Opening the card"></div>
{:else if stage === 'start'}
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
		background: var(--dn-mat);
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
