// Types shared by the message catalogs.

/** The dashboard's languages. */
export type Locale = 'en' | 'es';

/** Every supported locale, in the order the language picker lists them. */
export const LOCALES: readonly Locale[] = ['en', 'es'];

/**
 * A translation of the English catalog `T`: exactly the same keys (a missing
 * or extra key is a type error, and `catalog.test.ts` checks it again at run
 * time).
 */
export type Translation<T> = { readonly [K in keyof T]: string };
