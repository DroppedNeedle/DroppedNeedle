<script module lang="ts">
	import { SvelteMap } from 'svelte/reactivity';

	const NOTIFICATION_COOLDOWN_MS = 10 * 60 * 1000;
	const notifiedAt = new SvelteMap<string, number>();

	type DescribeProblem =
		(typeof import('$lib/features/health/components/problemText'))['describeProblem'];
	let cachedDescribe: DescribeProblem | null = null;
	let loadingDescribe: Promise<DescribeProblem> | null = null;

	function loadDescribeProblem(): Promise<DescribeProblem> {
		if (cachedDescribe) return Promise.resolve(cachedDescribe);
		if (!loadingDescribe) {
			loadingDescribe = import('$lib/features/health/components/problemText')
				.then((mod) => {
					cachedDescribe = mod.describeProblem;
					return mod.describeProblem;
				})
				.catch((err) => {
					loadingDescribe = null;
					throw err;
				});
		}
		return loadingDescribe;
	}

	type PopoverComponent = (typeof import('$lib/ui/Popover.svelte'))['default'];
	let cachedPopover: PopoverComponent | null = null;
	let loadingPopover: Promise<PopoverComponent> | null = null;

	// Healthy Home loads never render a health badge; keep Popover off the
	// initial Home bundle and load it only when a problem or degradation appears.
	function loadPopover(): Promise<PopoverComponent> {
		if (cachedPopover) return Promise.resolve(cachedPopover);
		if (!loadingPopover) {
			loadingPopover = import('$lib/ui/Popover.svelte')
				.then((mod) => {
					cachedPopover = mod.default;
					return mod.default;
				})
				.catch((err) => {
					loadingPopover = null;
					throw err;
				});
		}
		return loadingPopover;
	}
</script>

<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { Activity, TriangleAlert } from 'lucide-svelte';
	import { getSystemHealthQuery } from '$lib/features/settings/queries/system.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { PROVIDER_NAMES } from '$lib/utils/serviceError';
	import Button from '$lib/ui/Button.svelte';
	import type { ServiceHealthItem } from '$lib/features/settings/queries/system.svelte';
	import {
		countBySeverity,
		getAdminProblemsQuery
	} from '$lib/features/health/queries/problems.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';

	interface Props {
		/** On a phone, the admin's mark is its icon alone: the bar has no room for its words. */
		compact?: boolean;
		/** Bindable indicator state so TopBar can collapse its wordmark on narrow phones. */
		active?: boolean;
	}

	let { compact = false, active = $bindable(false) }: Props = $props();

	// A small square on a phone, with a finger's room round it.
	const SMALL =
		'max-sm:relative max-sm:mx-1.5 max-sm:w-6 max-sm:px-0 max-sm:after:absolute max-sm:after:-inset-2.5';

	const query = getSystemHealthQuery();
	// Admins see one mark for everything the Health tab lists; everyone
	// else sees the outside services' dot.
	const problemsQuery = getAdminProblemsQuery();
	const problems = $derived(problemsQuery.data?.problems ?? []);
	const counts = $derived(countBySeverity(problems));
	const lookAt = $derived(counts.warning + counts.info);
	const degraded = $derived<ServiceHealthItem[]>(query.data?.degraded ?? []);
	const hasDegradation = $derived(degraded.length > 0);

	// Health entries that are not an outside service, or that people know by
	// what they show rather than where it comes from.
	const healthNames: Record<string, string> = {
		wikidata: 'Wikipedia',
		acquisition_cleanup: 'Download cleanup'
	};

	function serviceLabel(s: string): string {
		return healthNames[s] ?? PROVIDER_NAMES[s] ?? s.charAt(0).toUpperCase() + s.slice(1);
	}

	function fallbackLabel(f: string | null | undefined): string | null {
		if (!f) return null;
		return serviceLabel(f);
	}

	// Track each service:capability independently so a healing outage stays quiet
	// when it returns, while a newly degraded capability can still speak up.
	$effect(() => {
		const now = Date.now();
		for (const [key, lastNotified] of notifiedAt) {
			if (now - lastNotified >= NOTIFICATION_COOLDOWN_MS) {
				notifiedAt.delete(key);
			}
		}

		const eligible = degraded.filter((item) => {
			const key = `${item.service}:${item.capability}`;
			return !notifiedAt.has(key);
		});

		if (!eligible.length) return;

		for (const item of eligible) {
			notifiedAt.set(`${item.service}:${item.capability}`, now);
		}

		const names = [...new Set(eligible.map((d) => serviceLabel(d.service)))];
		const cleanup = eligible.find((d) => d.service === 'acquisition_cleanup');
		if (cleanup && eligible.length === 1) {
			// the backend message already carries the retry note - show it verbatim
			toastStore.show({
				message: cleanup.message,
				type: 'info'
			});
			return;
		}
		if (cleanup) {
			const serviceVerb = names.length === 1 ? 'is' : 'are';
			toastStore.show({
				message: `${names.join(', ')} ${serviceVerb} having problems. Retrying automatically.`,
				type: 'info'
			});
			return;
		}
		// only claim "using a fallback" when every eligible service has one; most
		// (MusicBrainz, Last.fm, Wikipedia) don't, and the blanket line would lie
		const tail = eligible.every((d) => d.fallback) ? 'using a fallback for now.' : 'auto-retrying.';
		toastStore.show({
			message: `Trouble reaching ${names.join(', ')} - ${tail}`,
			type: 'info'
		});
	});

	let Popover = $state<PopoverComponent | null>(cachedPopover);
	let describe = $state<DescribeProblem | null>(cachedDescribe);
	let describeFailed = $state(false);
	const needsIndicator = $derived(
		authStore.isAdmin ? Boolean(counts.broken || lookAt) : hasDegradation
	);

	$effect(() => {
		active = needsIndicator;
	});

	$effect(() => {
		if (!needsIndicator || Popover) return;
		void loadPopover().then(
			(component) => {
				Popover = component;
			},
			(err) => {
				console.error('Loading health popover failed', err);
			}
		);
	});

	function ensureDescribe() {
		if (!authStore.isAdmin || describe) return;
		describeFailed = false;
		loadDescribeProblem().then(
			(fn) => {
				describe = fn;
			},
			(err) => {
				console.error('Loading problem details failed', err);
				describeFailed = true;
			}
		);
	}
</script>

{#if authStore.isAdmin}
	{#if (counts.broken || lookAt) && Popover}
		<Popover
			variant={counts.broken ? 'danger' : 'warning'}
			size="xs"
			icon={TriangleAlert}
			label={counts.broken ? `${counts.broken} need you` : `${lookAt} to look at`}
			title="What is wrong"
			buttonClass={compact ? SMALL : ''}
			labelClass={compact ? 'max-sm:sr-only' : ''}
			padding="none"
			onopen={ensureDescribe}
		>
			{#snippet children(close)}
				{#if describe}
					<ul class="divide-y divide-line">
						{#each problems.slice(0, 3) as problem (problem.kind + ':' + (problem.subject ?? '') + ':' + (problem.disk?.path ?? ''))}
							<li class="px-4 py-3 text-sm">{describe(problem).sentence}</li>
						{/each}
					</ul>
				{:else if describeFailed}
					<p class="px-4 py-3 text-sm text-muted">Couldn't load details.</p>
				{:else}
					<p class="px-4 py-3 text-sm text-muted">Loading details...</p>
				{/if}
				<div class="border-t border-line px-4 py-2.5">
					<Button variant="ghost" size="xs" href={settingsHref('status')} onclick={close}>
						See all problems
					</Button>
				</div>
			{/snippet}
		</Popover>
	{/if}
{:else if hasDegradation && Popover}
	<div class="relative">
		<Popover
			look="icon"
			icon={Activity}
			label="Service status: {degraded.length} degraded"
			title="Service status"
			buttonClass="text-warning"
			padding="none"
		>
			<div class="flex items-center gap-2 border-b border-line px-4 py-2.5">
				<TriangleAlert class="h-4 w-4 text-warning" aria-hidden="true" />
				<span class="text-sm font-semibold">
					{degraded.length}
					{degraded.length === 1 ? 'service' : 'services'} degraded
				</span>
			</div>
			<ul class="divide-y divide-line">
				{#each degraded as item (item.service + ':' + item.capability)}
					{@const fb = fallbackLabel(item.fallback)}
					<li class="px-4 py-3">
						<div class="flex items-center gap-2">
							<span class="h-2 w-2 shrink-0 rounded-full bg-warning" aria-hidden="true"></span>
							<span class="text-sm font-medium">{serviceLabel(item.service)}</span>
							<span class="text-xs text-muted">· {item.capability}</span>
						</div>
						<p class="mt-1 pl-4 text-xs text-muted">{item.message}</p>
						{#if fb}
							<p class="mt-0.5 pl-4 text-xs text-muted">
								Using <span class="font-medium text-muted">{fb}</span> instead. Auto-retrying.
							</p>
						{/if}
					</li>
				{/each}
			</ul>
		</Popover>
		<span
			class="pointer-events-none absolute right-1.5 top-1.5 h-2.5 w-2.5 rounded-full bg-warning ring-2 ring-base-100"
			aria-hidden="true"
		></span>
	</div>
{/if}
