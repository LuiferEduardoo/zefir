import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import { i18n } from '../../i18n/i18n.svelte.ts';
import LanguagePicker from './LanguagePicker.svelte';

afterEach(() => {
	i18n.locale = 'en';
});

describe('LanguagePicker', () => {
	it('names each language in itself and labels the picker in the current language', () => {
		const { body } = render(LanguagePicker, { props: { value: 'en', onChange: () => {} } });
		expect(body).toContain('>Language<');
		expect(body).toContain('>English<');
		expect(body).toContain('>Español<');

		i18n.locale = 'es';
		const spanish = render(LanguagePicker, { props: { value: 'es', onChange: () => {} } }).body;
		expect(spanish).toContain('>Idioma<');
		expect(spanish).toContain('>English<');
		expect(spanish).toContain('Los mensajes del servidor se muestran en inglés.');
	});
});
