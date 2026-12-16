<!--
	What a SettingsRow is set to now, drawn as what it is: words with a
	quieter part, a mono path, pills for switches (off ones dashed and struck
	through), and a thin bar for real progress. While its read is out it
	holds a line; a failed read says so. Styles are in settings.css.
-->
<script lang="ts">
	interface Pill {
		label: string;
		on: boolean;
	}

	interface Props {
		/** The read is still out. */
		loading?: boolean;
		/** The read failed and there is nothing to show. */
		failed?: boolean;
		text?: string;
		/** A quieter part after the text. */
		quiet?: string;
		/** A path or a script. */
		mono?: boolean;
		pills?: Pill[];
		/** Words between pills, as in an order ("then"). */
		between?: string;
		/** Real progress, 0 to 100. */
		percent?: number;
		tone?: 'success' | 'warning' | 'error';
	}

	let {
		loading = false,
		failed = false,
		text,
		quiet,
		mono = false,
		pills,
		between,
		percent,
		tone = 'success'
	}: Props = $props();
</script>

{#if failed}
	<p class="dn-val dn-val--quiet">Couldn't load</p>
{:else if loading}
	<span class="dn-val-wait skeleton" aria-label="Loading"></span>
{:else if pills}
	<p class="dn-pills">
		{#each pills as pill, index (pill.label)}
			{#if between && index > 0}<span class="dn-pills__between">{between}</span>{/if}
			{#if pill.on}<span>{pill.label}</span>{:else}<span data-off>
					<s>{pill.label}</s><span class="sr-only"> off</span>
				</span>{/if}
		{/each}
	</p>
{:else}
	<p class="dn-val" class:dn-val--mono={mono}>
		{text}{#if quiet}<span class="dn-val--quiet">{` ${quiet}`}</span>{/if}
	</p>
	{#if percent !== undefined}
		<span class="dn-meter" data-tone={tone} aria-hidden="true">
			<i style:width="{Math.min(100, Math.max(0, percent))}%"></i>
		</span>
	{/if}
{/if}
