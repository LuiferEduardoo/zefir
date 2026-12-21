// Light/dark theme preference, applied as `data-theme` on <html>.
// `system` follows `prefers-color-scheme` (see styles/global.css).

export type ThemeMode = 'system' | 'light' | 'dark';

const KEY = 'zefir.theme';
const MODES: readonly ThemeMode[] = ['system', 'light', 'dark'];

function read(): ThemeMode {
	try {
		const value = localStorage.getItem(KEY);
		return MODES.includes(value as ThemeMode) ? (value as ThemeMode) : 'system';
	} catch {
		return 'system';
	}
}

class Theme {
	mode = $state<ThemeMode>('system');

	/** Loads the saved preference and applies it. */
	init(): void {
		this.mode = read();
		this.#apply();
	}

	/** system → light → dark → system. */
	cycle(): void {
		this.set(MODES[(MODES.indexOf(this.mode) + 1) % MODES.length]);
	}

	set(mode: ThemeMode): void {
		this.mode = mode;
		try {
			if (mode === 'system') localStorage.removeItem(KEY);
			else localStorage.setItem(KEY, mode);
		} catch {
			// Storage unavailable (private mode): the choice lasts for this page only.
		}
		this.#apply();
	}

	#apply(): void {
		const root = document.documentElement;
		if (this.mode === 'system') delete root.dataset.theme;
		else root.dataset.theme = this.mode;
	}
}

export const theme = new Theme();
