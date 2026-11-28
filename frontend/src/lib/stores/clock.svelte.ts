// A single shared 1-second clock for live countdowns (the Wanted "next spin in 11:58"
// timers), so every card ticks together off ONE interval instead of N. Read nowSeconds()
// inside a $derived/template to track it; start the tick from a browser $effect.
let nowMs = $state(Date.now());

export function nowSeconds(): number {
	return nowMs / 1000;
}

// Refcounted start: the first consumer opens the interval, the last to clean up closes it.
// Pauses while the tab is hidden and snaps to current time immediately on return.
let consumers = 0;
let timer: ReturnType<typeof setInterval> | null = null;

function startTimer(): void {
	if (timer !== null) return;
	if (typeof document !== 'undefined' && document.hidden) return;
	nowMs = Date.now();
	timer = setInterval(() => {
		nowMs = Date.now();
	}, 1000);
}

function stopTimer(): void {
	if (timer !== null) {
		clearInterval(timer);
		timer = null;
	}
}

function handleVisibilityChange(): void {
	if (consumers <= 0) return;
	if (document.hidden) {
		stopTimer();
	} else {
		startTimer();
	}
}

export function startSharedClock(): () => void {
	consumers += 1;
	if (consumers === 1) {
		startTimer();
		if (typeof document !== 'undefined') {
			document.addEventListener('visibilitychange', handleVisibilityChange);
		}
	}
	return () => {
		consumers -= 1;
		if (consumers <= 0) {
			stopTimer();
			if (typeof document !== 'undefined') {
				document.removeEventListener('visibilitychange', handleVisibilityChange);
			}
			consumers = 0;
		}
	};
}
