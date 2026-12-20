<!--
	A duration field shown as m:ss, parsed to whole seconds. Keeps the raw
	text while focused so a half-typed value never jumps back to the last
	valid clock.
-->
<script lang="ts">
	import Input from '$lib/ui/Input.svelte';
	import { formatClock, parseClock } from '$lib/features/library/state/rules/types';

	interface Props {
		label: string;
		value: number | null;
		placeholder?: string;
		error?: string | null;
		onchange: (seconds: number | null) => void;
	}

	let { label, value, placeholder = '3:00', error = null, onchange }: Props = $props();

	let focused = $state(false);
	let draft = $state('');
	const shown = $derived(focused ? draft : value === null ? '' : formatClock(value));

	function handleFocus() {
		focused = true;
		draft = value === null ? '' : formatClock(value);
	}

	function handleInput(event: Event) {
		const raw = (event.currentTarget as HTMLInputElement).value;
		draft = raw;
		onchange(parseClock(raw));
	}

	function handleBlur() {
		focused = false;
	}
</script>

<Input
	{label}
	value={shown}
	{placeholder}
	mono
	error={Boolean(error)}
	onfocus={handleFocus}
	oninput={handleInput}
	onblur={handleBlur}
/>
