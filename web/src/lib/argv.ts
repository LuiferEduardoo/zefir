// Argument vectors (`migrate_cmd`, `command`) typed in a text box.
//
// The API takes an argv (`["npm", "run", "migrate"]`), never a shell line:
// Docker runs the first element as the program. Typing `npm run migrate` on
// one line used to become the single argument `"npm run migrate"`, a program
// that does not exist. So:
//
// - one non-empty line is split shell-style: whitespace separates arguments,
//   `'…'` keeps everything literally, `"…"` keeps spaces and understands `\"`
//   and `\\`, and a backslash outside quotes escapes the next character;
// - several non-empty lines keep the older form: each line is one argument,
//   taken as typed (trimmed).
//
// Nothing is expanded: `$VAR`, `*` and `~` stay literal, exactly as Docker
// passes them to the program.

/** The result of reading an argv text box. */
export interface ParsedArgv {
	/** The arguments; empty when the box is empty. */
	argv: string[];
	/** Set when the line cannot be split (an unclosed quote). */
	error: 'unclosedQuote' | null;
	/** `split` for one shell-style line, `lines` for one argument per line. */
	mode: 'split' | 'lines';
}

/** Splits one line shell-style (no expansion). */
export function splitShellWords(line: string): { argv: string[]; error: 'unclosedQuote' | null } {
	const argv: string[] = [];
	let current = '';
	let inWord = false;
	let quote: "'" | '"' | null = null;
	for (let i = 0; i < line.length; i++) {
		const c = line[i];
		if (quote === "'") {
			if (c === "'") quote = null;
			else current += c;
			continue;
		}
		if (quote === '"') {
			if (c === '"') quote = null;
			else if (c === '\\' && (line[i + 1] === '"' || line[i + 1] === '\\')) current += line[++i];
			else current += c;
			continue;
		}
		if (/\s/.test(c)) {
			if (inWord) argv.push(current);
			current = '';
			inWord = false;
		} else if (c === "'" || c === '"') {
			quote = c;
			inWord = true;
		} else if (c === '\\' && i + 1 < line.length) {
			current += line[++i];
			inWord = true;
		} else {
			current += c;
			inWord = true;
		}
	}
	if (quote) return { argv: [], error: 'unclosedQuote' };
	if (inWord) argv.push(current);
	return { argv, error: null };
}

/** Reads an argv text box: one shell-style line, or one argument per line. */
export function parseArgv(text: string): ParsedArgv {
	const lines = text
		.split('\n')
		.map((line) => line.trim())
		.filter(Boolean);
	if (lines.length > 1) return { argv: lines, error: null, mode: 'lines' };
	return { ...splitShellWords(lines[0] ?? ''), mode: 'split' };
}

/** Quotes one argument so that `splitShellWords` gives it back unchanged. */
export function quoteArg(arg: string): string {
	if (arg !== '' && /^[\w@%+=:,./$~*?{}[\]^!#&|;<>()-]+$/.test(arg)) return arg;
	return `'${arg.replaceAll("'", `'"'"'`)}'`;
}

/** Shows an argv as one shell-style line that `parseArgv` reads back as the same argv. */
export function formatArgv(argv: readonly string[] | null | undefined): string {
	return (argv ?? []).map(quoteArg).join(' ');
}

/**
 * True when the program (the first argument) contains whitespace: almost
 * always a whole command line typed as one argument. The server refuses it.
 */
export function programHasWhitespace(argv: readonly string[]): boolean {
	return argv.length > 0 && /\s/.test(argv[0]);
}
