<!--
	The one button. A variant is a look and a job; `class` is for layout only
	(gap, width, margin, flex), never colour or size. With `href` it is a link,
	with `as` a dropdown `summary` or a `label` for a control. It defaults to
	`type="button"`, so a form needs `type="submit"` on its submit button.
	Replaces the hand-written `btn btn-*` class sets.
-->
<script lang="ts" module>
	import type { Component, ComponentType, SvelteComponent } from 'svelte';
	import type { IconProps } from 'lucide-svelte';

	/** A Lucide icon or brand icon component, e.g. `Trash2` or `SpotifyIcon`. */
	export type KitIcon =
		| ComponentType<SvelteComponent<IconProps>>
		| Component<{ class?: string; 'aria-hidden'?: boolean | 'true' | 'false' }>;

	export type ButtonVariant =
		| 'neutral'
		| 'primary'
		| 'outline'
		| 'paper'
		| 'ghost'
		| 'caps'
		| 'caps-link'
		| 'disc'
		| 'key'
		| 'danger'
		| 'danger-ghost'
		| 'danger-outline'
		| 'warning'
		| 'warning-outline'
		| 'info'
		| 'lastfm'
		| 'listenbrainz'
		| 'spotify';

	/** `display` and `display-sm` are condensed caps, for a page header's or a band's buttons. */
	export type ButtonSize = 'xs' | 'sm' | 'md' | 'lg' | 'display' | 'display-sm';

	// Whole class strings, so Tailwind's scan finds every one. The dn-btn-*
	// looks live in kit.css: primary is the acid action fill in both themes,
	// neutral and outline a solid surface with an edge, paper an outline in
	// a paper card's ink (filled in that ink while `active`, a pressed
	// toggle), danger-outline a red outline (a destructive
	// action that sits beside outline buttons), warning-outline an amber
	// outline (a warning-state action that sits beside outline buttons), caps
	// a quiet mono uppercase link-like button (Back to top), caps-link the same
	// underlined (a card's "Why this?"), disc a round paper face with an ink
	// edge that sits over a cover (a sample's play button), key a hardware key
	// on a metal panel that stays down while `active` (the listening post's
	// Play the week), and the service variants (lastfm, listenbrainz, spotify)
	// that service's own colour.
	const buttonVariants: Record<ButtonVariant, string> = {
		neutral: 'btn dn-btn-neutral',
		primary: 'btn dn-btn-action',
		outline: 'btn dn-btn-outline',
		paper: 'btn dn-btn-paper',
		ghost: 'btn btn-ghost dn-btn-ghost',
		caps: 'btn btn-ghost dn-btn-ghost dn-btn-caps',
		'caps-link': 'btn btn-ghost dn-btn-ghost dn-btn-caps dn-btn-caps-link',
		disc: 'btn dn-btn-disc',
		key: 'btn dn-btn-key',
		danger: 'btn btn-error',
		'danger-ghost': 'btn btn-ghost dn-btn-ghost text-error',
		'danger-outline': 'btn dn-btn-danger-outline',
		warning: 'btn btn-warning',
		'warning-outline': 'btn dn-btn-warning-outline',
		info: 'btn btn-info',
		lastfm: 'btn btn-lastfm',
		listenbrainz: 'btn btn-listenbrainz',
		spotify: 'btn dn-btn-spotify'
	};

	const buttonSizes: Record<ButtonSize, string> = {
		xs: 'btn-xs',
		sm: 'btn-sm',
		md: 'dn-btn-md',
		lg: 'btn-lg',
		display: 'dn-btn-display',
		'display-sm': 'dn-btn-display-sm'
	};
</script>

<script lang="ts">
	import type { Snippet } from 'svelte';
	import type {
		HTMLAnchorAttributes,
		HTMLButtonAttributes,
		HTMLLabelAttributes
	} from 'svelte/elements';
	import { part } from './parts';

	type Attributes = Omit<
		HTMLButtonAttributes & HTMLAnchorAttributes & HTMLLabelAttributes,
		'type' | 'children'
	>;

	interface Props extends Attributes {
		variant?: ButtonVariant;
		size?: ButtonSize;
		/** Fully rounded ends, for a text button that sits among chips. */
		pill?: boolean;
		/** The pressed or current state of a toggle-like button. A ghost button
		 * shows it as a soft disc in the primary colour. */
		active?: boolean;
		/** A lamp before the label, lit or not; none when unset. For a `key`. */
		lamp?: boolean;
		/** The label may wrap onto more lines and the button never grows
		 * wider than its row, for a chip with a long label. */
		wrap?: boolean;
		/** Shows a spinner and blocks clicks. */
		loading?: boolean;
		/** Why it can't be pressed now. It is disabled, keeps its place, and says this in a tooltip. */
		locked?: string | null;
		/** Where that tooltip opens. */
		lockedTip?: 'top' | 'bottom';
		/** Shown in place of the label while loading, e.g. "Saving...". */
		loadingLabel?: string;
		icon?: KitIcon;
		iconPosition?: 'start' | 'end';
		/** Renders a link. */
		href?: string;
		/** Renders a dropdown's `summary` or a `label` (pass `for`) instead of a button. */
		as?: 'summary' | 'label';
		type?: 'button' | 'submit' | 'reset';
		ref?: HTMLElement | null;
		children?: Snippet;
	}

	let {
		variant = 'neutral',
		size = 'md',
		pill = false,
		active = false,
		lamp,
		wrap = false,
		loading = false,
		locked = null,
		lockedTip = 'top',
		loadingLabel,
		icon: Icon,
		iconPosition = 'start',
		href,
		as,
		type = 'button',
		disabled = false,
		ref = $bindable(null),
		class: className = '',
		children,
		...rest
	}: Props = $props();

	const iconSizes: Record<ButtonSize, string> = {
		xs: 'size-3.5',
		sm: 'size-4',
		md: 'size-4',
		lg: 'size-5',
		display: 'size-5',
		'display-sm': 'size-4'
	};
	const spinnerSizes: Record<ButtonSize, string> = {
		xs: 'loading loading-spinner loading-xs',
		sm: 'loading loading-spinner loading-sm',
		md: 'loading loading-spinner loading-sm',
		lg: 'loading loading-spinner loading-md',
		display: 'loading loading-spinner loading-sm',
		'display-sm': 'loading loading-spinner loading-sm'
	};

	const tag = $derived(href !== undefined ? 'a' : (as ?? 'button'));
	const blocked = $derived(Boolean(disabled) || loading || Boolean(locked));
	const whyId = $props.id();
	// With no icon to swap for the spinner, the spinner sits over the label,
	// which stays (unseen) so the button keeps its width and its name.
	const overlay = $derived(loading && !Icon && !loadingLabel);
	const classes = $derived(
		[
			buttonVariants[variant],
			buttonSizes[size],
			pill ? 'rounded-full' : '',
			active ? 'btn-active' : '',
			wrap ? 'dn-btn-wrap' : '',
			loading ? 'dn-btn-loading' : '',
			overlay ? 'relative' : '',
			tag !== 'button' && blocked ? 'btn-disabled' : '',
			className
		]
			.filter(Boolean)
			.join(' ')
	);
</script>

{#snippet button()}
	<svelte:element
		this={tag}
		bind:this={ref}
		aria-describedby={locked ? whyId : undefined}
		{...rest}
		data-part={part('button')}
		class={classes}
		href={tag === 'a' && !blocked ? href : undefined}
		type={tag === 'button' ? type : undefined}
		disabled={tag === 'button' ? blocked : undefined}
		aria-disabled={rest['aria-disabled'] ?? (tag !== 'button' && blocked ? true : undefined)}
		aria-busy={rest['aria-busy'] ?? (loading || undefined)}
	>
		{#if overlay}
			<span class="absolute inset-0 grid place-items-center" aria-hidden="true">
				<span class={spinnerSizes[size]}></span>
			</span>
			<span class="contents text-transparent">{@render children?.()}</span>
		{:else}
			{#if lamp !== undefined}
				<span class="dn-btn-lamp" class:is-lit={lamp} aria-hidden="true"></span>
			{/if}
			{#if loading && (iconPosition === 'start' || !Icon)}
				<span class={spinnerSizes[size]} aria-hidden="true"></span>
			{:else if Icon && iconPosition === 'start'}
				<Icon class={iconSizes[size]} aria-hidden="true" />
			{/if}
			{#if loading && loadingLabel}
				{loadingLabel}
			{:else}
				{@render children?.()}
			{/if}
			{#if Icon && iconPosition === 'end'}
				{#if loading}
					<span class={spinnerSizes[size]} aria-hidden="true"></span>
				{:else}
					<Icon class={iconSizes[size]} aria-hidden="true" />
				{/if}
			{/if}
		{/if}
	</svelte:element>
{/snippet}

{#if locked}
	<span
		class="tooltip inline-flex {lockedTip === 'top' ? 'tooltip-top' : 'tooltip-bottom'}"
		data-tip={locked}
	>
		{@render button()}
		<span id={whyId} class="sr-only">{locked}</span>
	</span>
{:else}
	{@render button()}
{/if}
