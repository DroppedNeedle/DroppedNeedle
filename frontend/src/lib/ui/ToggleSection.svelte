<!--
	An optional feature's section whose slide switch sits in its header. Off,
	the section is one row: the title, a one-line `summary` and the switch.
	On, the body mounts under a hairline, with a slide that is still under
	reduced motion and does not play when the section is drawn already on.
	Use it when one saved switch gates three or more controls that mean
	nothing while it is off; one or two use `ToggleRow` with `control`.
	Never for a setup-first connection card or a preset-linked group.
	The switch is the disclosure: it has `role="switch"`, no `aria-expanded`,
	`aria-controls` only while the body is mounted, and the status line as
	its description. The title sits in a heading (`headingLevel`, 3 by
	default) with a label for the switch inside it. `summary` is the status
	line, `description` replaces it while on, and `disabledReason` replaces
	both while disabled, followed by `fix`, a link to where it can be put
	right, when given. It is one line, cut short with the full text on
	hover, so the header keeps its height. `status` holds a chip beside the
	title and `error` a refusal from the server, both shown while the
	section is off.
	Turning the switch never clears the caller's draft and never moves focus.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';
	import { CircleX } from 'lucide-svelte';
	import Card from './Card.svelte';
	import { slide } from './motion';

	interface Props {
		title: string;
		/** The status line: what the feature is doing, in one short line. */
		summary: string;
		/** Replaces `summary` while the section is on. */
		description?: string;
		checked?: boolean;
		disabled?: boolean;
		/** Why the switch cannot be turned on; replaces the status line while disabled. */
		disabledReason?: string;
		/** Where the reason can be put right, linked after it while disabled. */
		fix?: { label: string; href: string };
		/** A refusal to show in the header, open or not. */
		error?: string | null;
		/** A chip beside the title. */
		status?: Snippet;
		headingLevel?: 2 | 3 | 4;
		/** The section's own id, for a jump link. */
		id?: string;
		/** Called with the new state after the person flips the switch. */
		onchange?: (checked: boolean) => void;
		children: Snippet;
	}

	let {
		title,
		summary,
		description,
		checked = $bindable(false),
		disabled = false,
		disabledReason,
		fix,
		error = null,
		status,
		headingLevel = 3,
		id,
		onchange,
		children
	}: Props = $props();

	const uid = $props.id();
	const titleId = `${uid}-title`;
	const inputId = `${uid}-switch`;
	const statusId = `${uid}-status`;
	const errorId = `${uid}-error`;
	const bodyId = `${uid}-body`;

	const showReason = $derived(disabled && Boolean(disabledReason));
	const statusText = $derived(
		showReason ? (disabledReason ?? '') : checked && description ? description : summary
	);
</script>

<Card as="section" variant="bordered" padding="none" {id} aria-labelledby={titleId}>
	<div class="grid grid-cols-[minmax(0,1fr)_auto] items-start gap-x-3 px-4 py-3">
		<div class="min-w-0">
			<div class="flex flex-wrap items-center gap-x-2 gap-y-1">
				<svelte:element
					this={`h${headingLevel}`}
					id={titleId}
					class="text-sm font-semibold text-title"
				>
					<label for={inputId} class={disabled ? '' : 'cursor-pointer'}>{title}</label>
				</svelte:element>
				{@render status?.()}
			</div>
			<p id={statusId} class="mt-0.5 flex h-5 items-center gap-1 text-sm text-muted">
				<span class="min-w-0 truncate" title={statusText}>
					{statusText}
				</span>{#if showReason && fix}<span class="shrink-0">
						- <a class="link" href={fix.href}>{fix.label}</a>
					</span>{/if}
			</p>
			{#if error}
				<p id={errorId} class="mt-1 flex items-start gap-1.5 text-sm text-error" role="alert">
					<CircleX class="mt-0.5 size-4 shrink-0" aria-hidden="true" />
					<span class="min-w-0">{error}</span>
				</p>
			{/if}
		</div>
		<input
			id={inputId}
			type="checkbox"
			role="switch"
			class="toggle toggle-sm toggle-primary mt-0.5 shrink-0"
			aria-controls={checked ? bodyId : undefined}
			aria-describedby={error ? `${statusId} ${errorId}` : statusId}
			{disabled}
			bind:checked
			onchange={() => onchange?.(checked)}
		/>
	</div>
	{#if checked}
		<div
			id={bodyId}
			role="group"
			aria-labelledby={titleId}
			class="space-y-4 border-t border-line px-4 py-3"
			transition:slide={{ duration: 180 }}
		>
			{@render children()}
		</div>
	{/if}
</Card>
