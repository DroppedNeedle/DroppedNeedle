<!--
	Mini Code Studio for one Custom block inside Card Studio: live interactive
	block preview on the left (matching the parent card's stock and width) beside
	three tabs on the right: Code (editor, 16 KB readout, Replace from paste,
	Copy skill, Run, SDK cheat sheet), Access (checkboxes for reads, actions,
	storage, plugin routes and named feeds, plus Use card sources), and Console.
-->
<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { untrack } from 'svelte';
	import { ArrowLeft, ClipboardPaste, Copy, Layers, Play } from 'lucide-svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import CodeField from '$lib/ui/CodeField.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import Tabs from '$lib/ui/Tabs.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { CardBridgeError } from '../bridge/errors';
	import { cardConsole } from '../console/log.svelte';
	import { buildBlockAgentSkill, skillSize, type SkillNamedFeed } from '../make/agentSkill';
	import CardConsole from '../make/CardConsole.svelte';
	import { copyText, readClipboard } from '../make/clipboard';
	import { DRAFT_STORAGE_LINE, copiedErrorsLine, errorsForAgent, ranLine } from '../make/copy';
	import { cardBytes, lintCardCode, lintLine, pastedLine } from '../make/paste';
	import Proof from '../make/Proof.svelte';
	import type { ProofView } from '../make/proof';
	import type {
		CardAction,
		CardCapabilities,
		CardPluginCapability,
		CustomBlockCode
	} from '../queries/cards.svelte';
	import CodeCardFrame from '../runtime/CodeCardFrame.svelte';
	import {
		ACTION_REGISTRY,
		READ_FEED_LIST,
		READ_FEED_REGISTRY,
		isCanonicalReadId,
		type CanonicalReadId
	} from '../runtime/manifest';
	import type { CodeCardSurface } from '../runtime/protocol';
	import { cardSafeStart } from '../runtime/safeStart.svelte';
	import { FRAME_CSP_OFF, FRAME_PAUSED_ALL } from '../runtime/theme';
	import { routeKey, skillRoutes, type CardRouteState } from '../state/sources';
	import {
		VISUAL_LIMITS,
		allowsFull,
		visualCapabilities,
		type VisualBlock
	} from '../visual/document';
	import { clampPatchToCardCaps, parseBlockPaste } from './blockPaste';
	import {
		BLOCK_ADDED_CARD_SOURCES,
		blockFeedsLimitLine,
		blockPluginsLimitLine,
		blockReadsLimitLine
	} from './copy';
	import type { StudioDraft } from './studio.svelte';

	interface Props {
		draft: StudioDraft;
		block: VisualBlock;
		view: ProofView;
		cardId: string;
		consoleCardId: string;
		isDraft: boolean;
		house: boolean;
		cspEnforced: boolean;
		pluginRoutes?: readonly CardRouteState[];
		namedFeeds?: readonly SkillNamedFeed[];
		onback: () => void;
	}

	let {
		draft,
		block,
		view = $bindable(),
		cardId,
		consoleCardId,
		isDraft,
		house,
		cspEnforced,
		pluginRoutes = [],
		namedFeeds = [],
		onback
	}: Props = $props();

	const HEIGHT_PRESETS = [
		{ value: '64', label: '64px' },
		{ value: '112', label: '112px' },
		{ value: '168', label: '168px' },
		{ value: '224', label: '224px' }
	];

	const SDK_ITEMS: readonly { call: string; note: string }[] = [
		{ call: 'dn.read(id, params)', note: 'Read data ticked in Access' },
		{ call: 'dn.feed(slug)', note: 'Admin named feed ticked in Access' },
		{ call: 'dn.plugin.get(plugin, path)', note: 'Also .post and .delete; ticked in Access' },
		{ call: 'dn.player.state', note: 'Now playing state; needs player.now in Access' },
		{
			call: 'dn.player.play(ref)',
			note: 'Also .queue(ref), .toggle(), .next(), .previous()'
		},
		{ call: 'dn.open(path)', note: 'Open an in-app page; needs open in Access' },
		{ call: 'dn.favorite(ref, on)', note: 'Needs favorite in Access' },
		{ call: 'dn.rate(ref, stars)', note: '0 to 5 stars; needs rate in Access' },
		{
			call: 'dn.storage.get(key)',
			note: 'Also .set, .delete, .list, .clear; needs Storage on'
		},
		{ call: 'dn.cover(ref, { size: 250 })', note: 'Returns a blob: URL for an <img>, or null' },
		{ call: 'dn.size', note: '{ width, rows, look, w, h, phone }' },
		{ call: 'dn.theme', note: '{ name, surface, reduced_motion }' },
		{ call: 'dn.spot / dn.visible', note: "This block's spot id and visibility" },
		{ call: "dn.on('visibility', fn)", note: "Also 'size', 'theme', 'player'" },
		{ call: 'dn.log(...)', note: 'Write a line to the Console tab' }
	];

	const ACTION_LIST = Object.keys(ACTION_REGISTRY) as CardAction[];
	const mac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform);

	let tab = $state<'code' | 'access' | 'console'>('code');
	let runHtml = $state(untrack(() => block.code?.html ?? ''));
	let pasteOpen = $state(false);
	let pasteBox = $state('');
	let frame = $state<CodeCardFrame | null>(null);

	const code = $derived<CustomBlockCode>(
		block.code ?? {
			html: '',
			height: VISUAL_LIMITS.customDefaultHeight,
			reads: [],
			does: [],
			storage: false,
			plugins: [],
			feeds: []
		}
	);
	const html = $derived(code.html);
	const bytes = $derived(cardBytes(html));
	const over = $derived(bytes > VISUAL_LIMITS.customHtmlBytes);
	const label = $derived(block.text?.trim() || 'Custom block');
	const height = $derived.by(() => {
		const raw = code.height ?? VISUAL_LIMITS.customDefaultHeight;
		return Math.min(
			VISUAL_LIMITS.customMaxHeight,
			Math.max(VISUAL_LIMITS.customMinHeight, Math.round(raw))
		);
	});
	const heightCss = $derived(`${height}px`);
	const blockConsoleId = $derived(`${consoleCardId}:${block.id}`);
	const surface = $derived<CodeCardSurface>(
		draft.stock === 'paper' || draft.stock === 'torn'
			? 'paper'
			: draft.stock === 'bordered'
				? 'bordered'
				: 'plain'
	);
	const frameSurface = $derived<CodeCardSurface>(surface === 'paper' ? 'paper' : 'plain');
	const cardCaps = $derived(visualCapabilities(draft.definition, draft.stock));
	const blockCaps = $derived<CardCapabilities>({
		reads: [...(code.reads ?? [])],
		does: [...(code.does ?? [])],
		storage: Boolean(code.storage),
		plugins: (code.plugins ?? []).map((entry) => ({ ...entry })),
		feeds: [...(code.feeds ?? [])],
		settings: [],
		sizes: allowsFull(draft.stock)
			? ['quarter', 'half', 'three_quarter', 'full']
			: ['quarter', 'half', 'three_quarter'],
		rows: [1, 2, 3],
		has_custom_code: true
	});
	const problems = $derived(
		cardConsole.lines(blockConsoleId).filter((line) => line.level !== 'log').length
	);
	const skill = $derived(
		buildBlockAgentSkill({
			pluginRoutes: skillRoutes(pluginRoutes, authStore.isAdmin),
			namedFeeds
		})
	);

	// Reads / plugins / feeds visible to this viewer in the Access tab.
	const visibleReads = $derived(
		READ_FEED_LIST.filter((entry) => !entry.adminOnly || authStore.isAdmin)
	);
	const callableRoutes = $derived(
		pluginRoutes.filter((route) => route.allowed && (route.auth === 'user' || authStore.isAdmin))
	);
	const displayedRoutes = $derived.by(() => {
		const listed = callableRoutes.map((route) => ({
			plugin: route.plugin,
			method: route.method,
			path: route.path,
			unavailable: false
		}));
		const knownKeys = listed.map((route) => routeKey(route));
		for (const declared of code.plugins ?? []) {
			const key = routeKey(declared);
			if (!knownKeys.includes(key)) {
				knownKeys.push(key);
				listed.push({
					plugin: declared.plugin,
					method: declared.method,
					path: declared.path,
					unavailable: true
				});
			}
		}
		return listed;
	});
	const displayedFeeds = $derived.by(() => {
		const listed = namedFeeds.map((feed) => ({
			slug: feed.slug,
			detail: feed.format.toUpperCase(),
			unavailable: false
		}));
		const knownSlugs = listed.map((feed) => feed.slug);
		for (const slug of code.feeds ?? []) {
			if (!knownSlugs.includes(slug)) {
				knownSlugs.push(slug);
				listed.push({ slug, detail: 'Not set up here', unavailable: true });
			}
		}
		return listed;
	});
	const totalCardReads = $derived(new Set(cardCaps.reads ?? []));
	const totalCardPlugins = $derived(
		new Set((cardCaps.plugins ?? []).map((entry) => routeKey(entry)))
	);
	const totalCardFeeds = $derived(new Set(cardCaps.feeds ?? []));
	const pausedAll = $derived(cardSafeStart.allPaused);

	// Card sources not yet checked on this block (for one-click "Use card sources").
	const missingCardSources = $derived.by(() => {
		const blockReads = new Set(code.reads ?? []);
		const out: string[] = [];
		for (const source of draft.definition.sources) {
			if (blockReads.has(source.read) || out.includes(source.read)) continue;
			if (!isCanonicalReadId(source.read)) continue;
			const meta = READ_FEED_REGISTRY[source.read];
			if (meta.adminOnly && !authStore.isAdmin) continue;
			if (house && meta.personalOnly) continue;
			out.push(source.read);
		}
		return out;
	});

	const draftDeps = {
		storage: async () => {
			throw new CardBridgeError('unavailable', DRAFT_STORAGE_LINE);
		}
	};

	// Keep Escape inside the mini Code Studio from closing the outer Studio modal:
	// close the paste box first, let CodeMirror handle Escape inside its shadow
	// root (where codeEditor.ts stops it before the modal), else step back.
	$effect(() => {
		const onEscapeCapture = (event: KeyboardEvent) => {
			if (event.key !== 'Escape') return;
			// Leave stacked confirmation dialogs above the Studio sheet alone.
			if (document.querySelectorAll('dialog[open]').length > 1) return;
			if (pasteOpen) {
				event.preventDefault();
				event.stopPropagation();
				pasteOpen = false;
				pasteBox = '';
				return;
			}
			const active = document.activeElement;
			if (
				active instanceof HTMLElement &&
				(active.closest('.code-host, .cm-editor') ||
					active.shadowRoot?.activeElement?.closest('.cm-editor'))
			) {
				return;
			}
			event.preventDefault();
			event.stopPropagation();
			onback();
		};
		window.addEventListener('keydown', onEscapeCapture, true);
		return () => {
			window.removeEventListener('keydown', onEscapeCapture, true);
		};
	});

	function run(line?: string, targetHtml = html) {
		cardConsole.clear(blockConsoleId);
		const lints = lintCardCode(targetHtml);
		for (const issue of lints) cardConsole.error(blockConsoleId, lintLine(issue));
		const unchanged = runHtml === targetHtml;
		runHtml = targetHtml;
		if (unchanged) frame?.reload();
		draft.status = line ?? ranLine(label, lints.length);
	}

	function applyPasteText(raw: string) {
		const res = parseBlockPaste(raw, { house, isAdmin: authStore.isAdmin });
		if (!res.ok) {
			draft.status = res.message;
			return;
		}
		const patch = clampPatchToCardCaps(
			{ ...res.patch, html: res.html },
			draft.definition,
			block.id
		);
		draft.updateCustomCode(block.id, patch);
		pasteOpen = false;
		pasteBox = '';
		const note = res.importedManifest
			? `${pastedLine(res.leftOut, true)} Imported access settings from the pasted manifest.`
			: pastedLine(res.leftOut, true);
		run(note, res.html);
	}

	async function pasteFromClipboard() {
		const text = await readClipboard();
		if (text === null) {
			pasteOpen = !pasteOpen;
			draft.status = 'Paste your block code below and press Apply paste.';
			return;
		}
		applyPasteText(text);
	}

	async function copySkill() {
		const ok = await copyText(skill);
		draft.status = ok
			? `Block agent skill copied (${skillSize(skill)}). Paste it into your coding agent.`
			: "Couldn't reach the clipboard.";
	}

	function errorLines(): string[] {
		return cardConsole
			.lines(blockConsoleId)
			.filter((line) => line.level !== 'log')
			.map((line) => (line.level === 'warn' ? `Refused: ${line.message}` : line.message));
	}

	async function copyErrors() {
		const failures = errorLines().slice(-20);
		draft.status = (await copyText(errorsForAgent(failures, html)))
			? copiedErrorsLine(failures.length)
			: "Couldn't reach the clipboard.";
	}

	function setHeight(next: number) {
		const clamped = Math.min(
			VISUAL_LIMITS.customMaxHeight,
			Math.max(VISUAL_LIMITS.customMinHeight, Math.round(next))
		);
		draft.updateCustomCode(block.id, { height: clamped });
	}

	function toggleRead(id: CanonicalReadId, on: boolean) {
		const prev = code.reads ?? [];
		if (on) {
			if (prev.includes(id)) return;
			if (!totalCardReads.has(id) && totalCardReads.size >= VISUAL_LIMITS.reads) {
				draft.status = blockReadsLimitLine(VISUAL_LIMITS.reads);
				return;
			}
			draft.updateCustomCode(block.id, { reads: [...prev, id] });
		} else {
			draft.updateCustomCode(block.id, { reads: prev.filter((item) => item !== id) });
		}
	}

	function useCardSources() {
		if (!missingCardSources.length) return;
		const next = [...(code.reads ?? [])];
		let totalCount = totalCardReads.size;
		for (const id of missingCardSources) {
			if (next.includes(id)) continue;
			if (totalCardReads.has(id)) {
				next.push(id);
			} else if (totalCount < VISUAL_LIMITS.reads) {
				next.push(id);
				totalCount += 1;
			}
		}
		draft.updateCustomCode(block.id, { reads: next });
		draft.status = BLOCK_ADDED_CARD_SOURCES;
	}

	function toggleAction(action: CardAction, on: boolean) {
		const prev = code.does ?? [];
		const next = on ? [...new Set([...prev, action])] : prev.filter((item) => item !== action);
		draft.updateCustomCode(block.id, { does: next });
	}

	function togglePlugin(route: CardPluginCapability, on: boolean) {
		const key = routeKey(route);
		const prev = code.plugins ?? [];
		if (on) {
			if (prev.some((each) => routeKey(each) === key)) return;
			if (!totalCardPlugins.has(key) && totalCardPlugins.size >= VISUAL_LIMITS.plugins) {
				draft.status = blockPluginsLimitLine(VISUAL_LIMITS.plugins);
				return;
			}
			draft.updateCustomCode(block.id, {
				plugins: [...prev, { plugin: route.plugin, method: route.method, path: route.path }]
			});
		} else {
			draft.updateCustomCode(block.id, {
				plugins: prev.filter((each) => routeKey(each) !== key)
			});
		}
	}

	function toggleFeed(slug: string, on: boolean) {
		const prev = code.feeds ?? [];
		if (on) {
			if (prev.includes(slug)) return;
			if (!totalCardFeeds.has(slug) && totalCardFeeds.size >= VISUAL_LIMITS.feeds) {
				draft.status = blockFeedsLimitLine(VISUAL_LIMITS.feeds);
				return;
			}
			draft.updateCustomCode(block.id, { feeds: [...prev, slug] });
		} else {
			draft.updateCustomCode(block.id, { feeds: prev.filter((each) => each !== slug) });
		}
	}

	const tabs = $derived([
		{ id: 'code' as const, label: 'Code' },
		{ id: 'access' as const, label: 'Access' },
		{ id: 'console' as const, label: `Console (${problems})` }
	]);
</script>

<div class="dn-bce">
	<div class="dn-bce__head">
		<Button variant="caps" size="sm" icon={ArrowLeft} onclick={onback}>Back to card</Button>
		<span class="dn-bce__name">{label}</span>
		<StatusChip size="xs">Custom block</StatusChip>
		<div class="dn-bce__heights">
			<SegmentedChoice
				label="Block height"
				size="xs"
				options={HEIGHT_PRESETS}
				value={String(height)}
				onchange={(val) => setHeight(Number(val))}
			/>
		</div>
	</div>

	<div class="dn-bce__grid">
		<div class="dn-bce__proof">
			<Proof bind:view sizes={cardCaps.sizes} rows={cardCaps.rows} fill>
				{#snippet plate(box, shown)}
					<div
						class="dn-bce__plate"
						class:dn-bce__plate--bordered={surface === 'bordered'}
						class:dn-bce__plate--paper={surface === 'paper'}
						class:dn-card-paper={surface === 'paper'}
					>
						{#if !cspEnforced}
							<div class="dn-bce__notice" role="status">
								<p class="dn-bce__notice-title">{label}</p>
								<p class="dn-bce__notice-copy">{FRAME_CSP_OFF}</p>
								{#if authStore.isAdmin}
									<Button variant="caps-link" size="xs" href={settingsHref('content-policy')}>
										Security settings
									</Button>
								{/if}
							</div>
						{:else if pausedAll}
							<div class="dn-bce__notice" role="status">
								<p class="dn-bce__notice-title">{label}</p>
								<p class="dn-bce__notice-copy">{FRAME_PAUSED_ALL}</p>
								<Button variant="caps-link" size="xs" onclick={() => cardSafeStart.resumeAll()}>
									Start them
								</Button>
							</div>
						{:else}
							<div class="dn-bce__frame-wrap" style:height={heightCss}>
								<CodeCardFrame
									bind:this={frame}
									{cardId}
									consoleId={blockConsoleId}
									spotId="block-proof-{cardId}:{block.id}"
									title={label}
									html={runHtml}
									stock={frameSurface}
									width={shown.width}
									rows={shown.rows}
									look={box.look}
									capabilities={blockCaps}
									settings={{}}
									eager
									arranging={false}
									phone={shown.phone}
									themeKey={shown.theme}
									bridgeDeps={isDraft ? draftDeps : undefined}
									{heightCss}
								/>
							</div>
						{/if}
					</div>
				{/snippet}
				{#snippet foot(box)}
					dn.size w {box.w} · h {height} · {box.look}
				{/snippet}
			</Proof>
		</div>

		<div class="dn-bce__pane">
			<Tabs
				{tabs}
				selected={tab}
				onselect={(next) => (tab = next)}
				label="Custom block"
				idPrefix="block-code"
				look="caps"
				class="dn-bce__tabs"
				panelClass="dn-bce__panel"
			>
				<div class="dn-bce__body">
					{#if tab === 'code'}
						<div class="dn-bce__source">
							<div class="dn-bce__bar">
								<span class="dn-bce__size" class:is-over={over}>
									{(bytes / 1024).toFixed(1)} / 16 KB
								</span>
								<span class="dn-bce__grow"></span>
								<Button variant="outline" size="sm" icon={Copy} onclick={() => void copySkill()}>
									Copy skill
								</Button>
								<Button
									variant="outline"
									size="sm"
									icon={ClipboardPaste}
									onclick={() => void pasteFromClipboard()}
								>
									Replace from paste
								</Button>
								<Button
									variant="neutral"
									size="sm"
									icon={Play}
									aria-keyshortcuts="Meta+Enter Control+Enter"
									onclick={() => run()}
								>
									Run <span class="dn-bce__key">{mac ? 'Cmd' : 'Ctrl'}+Enter</span>
								</Button>
							</div>

							{#if pasteOpen}
								<div class="dn-bce__paste">
									<TextAreaField
										label="Paste block HTML"
										rows={4}
										bind:value={pasteBox}
										placeholder="Paste HTML (with optional dn-block JSON script) here..."
									/>
									<div class="dn-bce__paste-acts">
										<Button
											variant="neutral"
											size="xs"
											disabled={!pasteBox.trim()}
											onclick={() => applyPasteText(pasteBox)}
										>
											Apply paste
										</Button>
										<Button
											variant="ghost"
											size="xs"
											onclick={() => {
												pasteOpen = false;
												pasteBox = '';
											}}
										>
											Cancel
										</Button>
									</div>
								</div>
							{/if}

							<CodeField
								label="Block code"
								language="html"
								bind:value={
									() => html, (next: string) => draft.updateCustomCode(block.id, { html: next })
								}
								problems={lintCardCode}
								onrun={() => run()}
								error={over ? 'The block is over 16 KB. Make it smaller to save it.' : null}
							/>

							<details class="dn-bce__sheet">
								<summary>SDK cheat sheet</summary>
								<div class="dn-bce__sheet-body">
									<dl class="dn-bce__list">
										{#each SDK_ITEMS as item (item.call)}
											<div class="dn-bce__row">
												<dt><code>{item.call}</code></dt>
												<dd>{item.note}</dd>
											</div>
										{/each}
									</dl>
									<div class="dn-bce__notes">
										<p>
											A ref is <code>{'{ kind, id }'}</code>. Actions run only inside a click in the
											block.
										</p>
										<p>
											Tokens: <code>var(--color-base-content)</code>,
											<code>var(--dn-muted)</code>, <code>var(--dn-title)</code>,
											<code>var(--dn-line)</code>
										</p>
										<p>
											Classes: <code>.dn-kicker</code> <code>.dn-title</code>
											<code>.dn-figure</code> <code>.dn-cover</code> <code>.dn-chip</code>
											<code>.dn-btn</code> <code>.dn-btn--play</code>
										</p>
									</div>
								</div>
							</details>
						</div>
					{:else if tab === 'access'}
						<div class="dn-bce__access">
							<section class="dn-bce__sec">
								<div class="dn-bce__sec-head">
									<p class="dn-studio-group">
										Reads ({totalCardReads.size} / {VISUAL_LIMITS.reads} on card)
									</p>
									{#if missingCardSources.length > 0}
										<Button variant="outline" size="xs" icon={Layers} onclick={useCardSources}>
											Use card sources
										</Button>
									{/if}
								</div>
								<div class="dn-bce__checks">
									{#each visibleReads as entry (entry.id)}
										{@const checked = (code.reads ?? []).includes(entry.id)}
										{@const personalBlocked = house && entry.personalOnly}
										{@const capBlocked =
											!checked &&
											!totalCardReads.has(entry.id) &&
											totalCardReads.size >= VISUAL_LIMITS.reads}
										<label class="dn-bce__check" class:is-disabled={personalBlocked || capBlocked}>
											<input
												type="checkbox"
												class="checkbox checkbox-xs"
												{checked}
												disabled={personalBlocked || capBlocked}
												onchange={(event) => toggleRead(entry.id, event.currentTarget.checked)}
											/>
											<span class="dn-bce__check-text">
												<span class="dn-bce__check-label">{entry.label}</span>
												<span class="dn-bce__check-id">{entry.id}</span>
												{#if personalBlocked}
													<span class="dn-bce__check-note">Not on house cards</span>
												{/if}
											</span>
										</label>
									{/each}
								</div>
							</section>

							<section class="dn-bce__sec">
								<p class="dn-studio-group">Actions</p>
								<div class="dn-bce__checks">
									{#each ACTION_LIST as action (action)}
										{@const entry = ACTION_REGISTRY[action]}
										{@const checked = (code.does ?? []).includes(action)}
										<label class="dn-bce__check">
											<input
												type="checkbox"
												class="checkbox checkbox-xs"
												{checked}
												onchange={(event) => toggleAction(action, event.currentTarget.checked)}
											/>
											<span class="dn-bce__check-text">
												<span class="dn-bce__check-label">{entry.label}</span>
												<span class="dn-bce__check-id">{action}</span>
											</span>
										</label>
									{/each}
								</div>
							</section>

							<section class="dn-bce__sec">
								<p class="dn-studio-group">Storage</p>
								<ToggleRow
									label="Block storage (dn.storage)"
									description="Keeps per-person notes for this card (up to 64 KB)."
									bind:checked={
										() => Boolean(code.storage),
										(on: boolean) => draft.updateCustomCode(block.id, { storage: on })
									}
								/>
							</section>

							{#if displayedRoutes.length > 0}
								<section class="dn-bce__sec">
									<p class="dn-studio-group">
										Plugin routes ({totalCardPlugins.size} / {VISUAL_LIMITS.plugins})
									</p>
									<div class="dn-bce__checks">
										{#each displayedRoutes as route (routeKey(route))}
											{@const key = routeKey(route)}
											{@const checked = (code.plugins ?? []).some((e) => routeKey(e) === key)}
											{@const capBlocked =
												!checked &&
												!totalCardPlugins.has(key) &&
												totalCardPlugins.size >= VISUAL_LIMITS.plugins}
											<label class="dn-bce__check" class:is-disabled={capBlocked}>
												<input
													type="checkbox"
													class="checkbox checkbox-xs"
													{checked}
													disabled={capBlocked}
													onchange={(event) => togglePlugin(route, event.currentTarget.checked)}
												/>
												<span class="dn-bce__check-text">
													<span class="dn-bce__check-label">
														{route.plugin} · {route.method}
													</span>
													<span class="dn-bce__check-id">{route.path}</span>
													{#if route.unavailable}
														<span class="dn-bce__check-note">Not set up here</span>
													{/if}
												</span>
											</label>
										{/each}
									</div>
								</section>
							{/if}

							{#if displayedFeeds.length > 0}
								<section class="dn-bce__sec">
									<p class="dn-studio-group">
										Named feeds ({totalCardFeeds.size} / {VISUAL_LIMITS.feeds})
									</p>
									<div class="dn-bce__checks">
										{#each displayedFeeds as feed (feed.slug)}
											{@const checked = (code.feeds ?? []).includes(feed.slug)}
											{@const capBlocked =
												!checked &&
												!totalCardFeeds.has(feed.slug) &&
												totalCardFeeds.size >= VISUAL_LIMITS.feeds}
											<label class="dn-bce__check" class:is-disabled={capBlocked}>
												<input
													type="checkbox"
													class="checkbox checkbox-xs"
													{checked}
													disabled={capBlocked}
													onchange={(event) => toggleFeed(feed.slug, event.currentTarget.checked)}
												/>
												<span class="dn-bce__check-text">
													<span class="dn-bce__check-label">{feed.slug}</span>
													<span class="dn-bce__check-id">{feed.detail}</span>
												</span>
											</label>
										{/each}
									</div>
								</section>
							{/if}
						</div>
					{:else}
						<CardConsole cardId={blockConsoleId} oncopy={() => void copyErrors()} />
					{/if}
				</div>
			</Tabs>
		</div>
	</div>
</div>

<style>
	.dn-bce {
		display: flex;
		flex-direction: column;
		gap: 0.875rem;
		flex: 1 1 auto;
		min-height: 0;
		min-width: 0;
		max-width: 100%;
	}
	.dn-bce__head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem 0.75rem;
		padding-bottom: 0.625rem;
		border-bottom: 1px solid var(--dn-line);
		min-width: 0;
	}
	.dn-bce__name {
		font-size: 0.9375rem;
		font-weight: 600;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		max-width: 18rem;
	}
	.dn-bce__heights {
		margin-left: auto;
	}
	.dn-bce__grid {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 1.25rem;
		align-items: start;
		min-width: 0;
		max-width: 100%;
	}
	@media (min-width: 1024px) {
		.dn-bce__grid {
			grid-template-columns: minmax(0, 1fr) minmax(0, 1.15fr);
			align-items: stretch;
			flex: 1 1 auto;
			min-height: 0;
		}
		.dn-bce__pane {
			min-height: 0;
		}
	}
	.dn-bce__proof {
		display: flex;
		flex-direction: column;
		min-width: 0;
		min-height: 0;
	}
	.dn-bce__plate {
		display: flex;
		flex-direction: column;
		justify-content: flex-start;
		width: 100%;
		height: 100%;
		overflow: hidden;
		border-radius: inherit;
	}
	.dn-bce__plate--bordered {
		padding: 1rem 1.125rem;
		border: 1px solid var(--dn-edge);
	}
	.dn-bce__plate--paper {
		padding: 1rem 1.125rem;
		background: var(--dn-paper);
		color: var(--dn-paper-content);
		border: 1px solid var(--dn-paper-border);
		--dn-line: var(--dn-paper-border);
	}
	.dn-bce__frame-wrap {
		width: 100%;
		flex-shrink: 0;
		overflow: hidden;
		border-radius: var(--radius-field, 0.5rem);
	}
	.dn-bce__notice {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		justify-content: center;
		gap: 0.5rem;
		height: 100%;
		padding: 1rem 1.25rem;
	}
	.dn-bce__notice-title {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-title, var(--color-base-content));
	}
	.dn-bce__notice-copy {
		margin: 0;
		font-size: 0.875rem;
		color: var(--dn-muted);
	}
	.dn-bce__pane {
		display: flex;
		flex-direction: column;
		min-width: 0;
		max-width: 100%;
		overflow: hidden;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box, 0.75rem);
		background: var(--color-base-100);
	}
	.dn-bce__pane :global(.dn-bce__tabs) {
		padding-inline: 0.875rem;
		flex-shrink: 0;
	}
	.dn-bce__pane :global(.dn-bce__panel) {
		flex: 1 1 auto;
		min-height: 0;
		min-width: 0;
		overflow-y: auto;
		overflow-x: hidden;
	}
	.dn-bce__body {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.75rem;
		min-width: 0;
		padding: 0.875rem;
		border-top: 1px solid var(--dn-line);
	}
	.dn-bce__source {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.625rem;
		min-width: 0;
		--dn-code-min-height: 14rem;
		--dn-code-max-height: 24rem;
	}
	@media (min-width: 1024px) {
		.dn-bce__source {
			--dn-code-min-height: 16rem;
			--dn-code-max-height: min(44dvh, 28rem);
		}
	}
	.dn-bce__bar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
		min-width: 0;
	}
	.dn-bce__grow {
		flex: 1 1 auto;
	}
	.dn-bce__size {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-bce__size.is-over {
		color: var(--color-error);
	}
	.dn-bce__key {
		margin-left: 0.25rem;
		padding: 0 0.25rem;
		border: 1px solid var(--dn-line);
		border-radius: 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 400;
		color: var(--dn-muted);
	}
	.dn-bce__paste {
		display: grid;
		gap: 0.5rem;
		padding: 0.625rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field, 0.5rem);
		background: var(--color-base-200);
	}
	.dn-bce__paste-acts {
		display: flex;
		gap: 0.375rem;
	}
	.dn-bce__sheet {
		min-width: 0;
		max-width: 100%;
		overflow: hidden;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field, 0.5rem);
		background: var(--color-base-200);
	}
	.dn-bce__sheet summary {
		padding: 0.5rem 0.75rem;
		cursor: pointer;
		font-size: 0.8125rem;
		font-weight: 600;
		color: var(--dn-muted);
		user-select: none;
		border-radius: calc(var(--radius-field, 0.5rem) - 1px);
	}
	.dn-bce__sheet summary:hover {
		color: var(--color-base-content);
	}
	.dn-bce__sheet summary:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}
	.dn-bce__sheet-body {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.625rem;
		padding: 0.625rem 0.75rem 0.75rem;
		border-top: 1px solid var(--dn-line);
		min-width: 0;
	}
	.dn-bce__list {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.375rem;
		margin: 0;
		min-width: 0;
	}
	.dn-bce__row {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.125rem 0.75rem;
		min-width: 0;
		font-size: 0.75rem;
		line-height: 1.45;
	}
	@media (min-width: 640px) {
		.dn-bce__row {
			grid-template-columns: minmax(0, 13.5rem) minmax(0, 1fr);
			align-items: baseline;
		}
	}
	.dn-bce__row dt,
	.dn-bce__row dd {
		margin: 0;
		min-width: 0;
		overflow-wrap: anywhere;
	}
	.dn-bce__row dt code,
	.dn-bce__notes code {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--color-base-content);
	}
	.dn-bce__row dd {
		color: var(--dn-muted);
	}
	.dn-bce__notes {
		display: grid;
		gap: 0.25rem;
		padding-top: 0.5rem;
		border-top: 1px solid var(--dn-line);
		font-size: 0.75rem;
		line-height: 1.45;
		color: var(--dn-muted);
	}
	.dn-bce__notes p {
		margin: 0;
		overflow-wrap: anywhere;
	}
	.dn-bce__access {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 1rem;
		min-width: 0;
	}
	.dn-bce__sec {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.5rem;
		min-width: 0;
	}
	.dn-bce__sec-head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
	}
	.dn-bce__sec-head .dn-studio-group {
		margin: 0;
	}
	.dn-bce__checks {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.375rem;
		min-width: 0;
	}
	@media (min-width: 640px) {
		.dn-bce__checks {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}
	}
	.dn-bce__check {
		display: flex;
		align-items: flex-start;
		gap: 0.5rem;
		min-width: 0;
		padding: 0.375rem 0.5rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field, 0.5rem);
		cursor: pointer;
	}
	.dn-bce__check.is-disabled {
		color: var(--dn-muted);
		background: var(--color-base-200);
		cursor: not-allowed;
	}
	.dn-bce__check-text {
		display: grid;
		min-width: 0;
	}
	.dn-bce__check-label {
		font-size: 0.8125rem;
		font-weight: 600;
		line-height: 1.25;
		overflow-wrap: anywhere;
	}
	.dn-bce__check-id {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		color: var(--dn-muted);
		overflow-wrap: anywhere;
	}
	.dn-bce__check-note {
		font-size: 0.6875rem;
		color: var(--dn-muted);
	}
</style>
