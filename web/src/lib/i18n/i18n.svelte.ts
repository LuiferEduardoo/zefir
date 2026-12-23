// The dashboard's language: a per-browser preference (localStorage), falling
// back to the browser's language, then English. `t` reads the current locale,
// so templates that call it re-render when the language changes.

import { CATALOGS, type MessageKey } from './catalog.ts';
import { LOCALES, type Locale } from './types.ts';

export type { Locale } from './types.ts';
export type { MessageKey } from './catalog.ts';
export { LOCALES } from './types.ts';

const KEY = 'zefir.locale';

/** The supported locale matching a BCP 47 tag (`es-AR` → `es`), if any. */
export function matchLocale(tag: string | null | undefined): Locale | null {
	const base = tag?.trim().toLowerCase().split(/[-_]/)[0];
	return LOCALES.find((l) => l === base) ?? null;
}

/** The saved preference, else the browser's languages, else English. */
export function detectLocale(): Locale {
	try {
		const saved = matchLocale(localStorage.getItem(KEY));
		if (saved) return saved;
	} catch {
		// Storage unavailable: fall through to the browser's language.
	}
	try {
		for (const tag of navigator.languages ?? [navigator.language]) {
			const match = matchLocale(tag);
			if (match) return match;
		}
	} catch {
		// No navigator (tests): English.
	}
	return 'en';
}

class I18n {
	/** The current locale. */
	locale = $state<Locale>('en');

	/** Picks the saved or browser locale and applies it to `<html lang>`. */
	init(): void {
		this.locale = detectLocale();
		this.#apply();
	}

	/** Switches the language and remembers it in this browser. */
	set(locale: Locale): void {
		this.locale = locale;
		try {
			localStorage.setItem(KEY, locale);
		} catch {
			// Storage unavailable (private mode): the choice lasts for this page only.
		}
		this.#apply();
	}

	#apply(): void {
		try {
			document.documentElement.lang = this.locale;
		} catch {
			// No document (tests).
		}
	}
}

export const i18n = new I18n();

export type Params = Record<string, string | number>;

/** Replaces `{name}` placeholders; unknown ones are left as they are. */
export function interpolate(template: string, params?: Params): string {
	if (!params) return template;
	return template.replace(/\{(\w+)\}/g, (match, name: string) =>
		name in params ? String(params[name]) : match
	);
}

/** The message `key` in the current language, with `{placeholders}` filled. */
export function t(key: MessageKey, params?: Params): string {
	return interpolate(CATALOGS[i18n.locale][key] ?? CATALOGS.en[key] ?? key, params);
}

/** Keys that have `.one`/`.other` plural variants, without the suffix. */
export type PluralKey = MessageKey extends infer K ? (K extends `${infer B}.other` ? B : never) : never;

/** A plural message: `{count}` is the count, formatted for the locale. */
export function tn(key: PluralKey, count: number, params?: Params): string {
	const form = new Intl.PluralRules(i18n.locale).select(count) === 'one' ? 'one' : 'other';
	return t(`${key}.${form}` as MessageKey, { count: formatInteger(count), ...params });
}

/** Whether `key` exists (for messages keyed by API values). */
export function has(key: string): key is MessageKey {
	return key in CATALOGS.en;
}

/**
 * The translation of an API value (a status, tier, trigger…) under `prefix`,
 * for example `tv('status', 'running')` → `status.running`. Unknown values are
 * shown humanized ("starting_candidate" → "Starting candidate").
 */
export function tv(prefix: string, value: string, fallback?: (value: string) => string): string {
	const key = `${prefix}.${value}`;
	return has(key) ? t(key) : fallback ? fallback(value) : value;
}

/** An integer with the locale's digit grouping. */
export function formatInteger(value: number): string {
	return new Intl.NumberFormat(i18n.locale).format(value);
}
