import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import { i18n } from '../../i18n/i18n.svelte.ts';
import LoginForm from './LoginForm.svelte';
import SetupForm from './SetupForm.svelte';

afterEach(() => {
	i18n.locale = 'en';
});

const onSubmit = () => {};

describe('LoginForm', () => {
	it('shows the lockout countdown instead of the error', () => {
		const { body } = render(LoginForm, { props: { busy: false, error: 'bad', retryIn: 7, onSubmit } });
		expect(body).toContain('Try again in 7 s');
		expect(body).not.toContain('>bad<');
	});

	it('shows the error when not locked out', () => {
		const { body } = render(LoginForm, {
			props: { busy: false, error: 'Invalid username or password.', retryIn: 0, onSubmit }
		});
		expect(body).toContain('Invalid username or password.');
	});

	it('is recognizable and usable by password managers', () => {
		const { body } = render(LoginForm, { props: { busy: false, error: null, retryIn: 0, onSubmit } });
		const input = (id: string) => body.match(/<input[^>]*>/g)?.find((tag) => tag.includes(`id="${id}"`)) ?? '';
		expect(input('username')).toContain('name="username"');
		expect(input('username')).toContain('autocomplete="username"');
		expect(input('password')).toContain('type="password"');
		expect(input('password')).toContain('name="password"');
		expect(input('password')).toContain('autocomplete="current-password"');
		expect(body).toMatch(/<button type="button" aria-label="Show password"/);
		// Filling may fire no events, so an apparently empty form can be submitted.
		expect(body.match(/<button[^>]*type="submit"[^>]*>/)?.[0]).not.toContain('disabled');
	});

	it('renders in Spanish', () => {
		i18n.locale = 'es';
		const { body } = render(LoginForm, { props: { busy: false, error: null, retryIn: 7, onSubmit } });
		expect(body).toContain('Nombre de usuario');
		expect(body).toContain('Contraseña');
		expect(body).toContain('Se podrá reintentar en 7 s.');
		expect(body).toContain('Iniciar sesión');
	});
});

describe('SetupForm', () => {
	it('says where to read the setup token, in English and Spanish', () => {
		const english = render(SetupForm, { props: { busy: false, error: null, onSubmit } }).body;
		expect(english).toContain('sudo cat /var/lib/zefir/setup-token');
		expect(english).toContain('Create admin and sign in');

		i18n.locale = 'es';
		const spanish = render(SetupForm, { props: { busy: false, error: null, onSubmit } }).body;
		expect(spanish).toContain('Token de configuración');
		expect(spanish).toContain('Se lee en el servidor: sudo cat /var/lib/zefir/setup-token');
		expect(spanish).toContain('Crear administrador e iniciar sesión');
	});
});
