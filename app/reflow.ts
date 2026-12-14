// leading indent plus an optional list marker; continuation lines hang under the text after it
let prefixPattern = /^\s*(?:(?:[-*+]|\d+[.)])\s+)?/;
let listItemPattern = /^\s*(?:[-*+]|\d+[.)])\s/;
let markerPattern = /^(?:[-*+]|\d+[.)])$/;
let keyPattern = /^[A-Za-z0-9][A-Za-z0-9-]*:$/;
let trailerPattern = /^[A-Za-z0-9][A-Za-z0-9-]*: \S/;
// a hyphenated key (Signed-off-by, Co-authored-by, Change-Id) is a trailer even on its own
let hyphenatedTrailerPattern = /^[A-Za-z0-9]+(?:-[A-Za-z0-9]+)+: \S/;

/**
 * Rewraps each paragraph of `text` to at most `width` columns. Blank lines and list items start new paragraphs.
 * In a paragraph with a hyphenated `Key-Name: value` line (Signed-off-by, Co-authored-by, Change-Id) or with two
 * or more `Key: value` lines, every `Key: value` line is a trailer and is left as is on its own line.
 * Otherwise a single `Key: value` line is filled like prose, so a long "Note: ..." line still wraps.
 */
export function reflow(text: string, width: number): string {
    let out: string[] = [];
    let paragraph: string[] = [];
    let flush = () => {
        let hasTrailers =
            paragraph.some((line) => hyphenatedTrailerPattern.test(line)) ||
            paragraph.filter((line) => trailerPattern.test(line)).length > 1;
        let run: string[] = [];
        for (let line of paragraph) {
            if (hasTrailers && trailerPattern.test(line)) {
                if (run.length > 0) {
                    out.push(...fill(run, width));
                }
                run = [];
                out.push(line);
            } else {
                run.push(line);
            }
        }
        if (run.length > 0) {
            out.push(...fill(run, width));
        }
        paragraph = [];
    };

    for (let line of text.split("\n")) {
        if (line.trim() === "") {
            flush();
            out.push(line);
        } else {
            if (listItemPattern.test(line)) {
                flush();
            }
            paragraph.push(line);
        }
    }
    flush();

    return out.join("\n");
}

function fill(lines: string[], width: number): string[] {
    let prefix = lines[0].match(prefixPattern)![0];
    let hang = " ".repeat(prefix.length);
    let words: string[] = [];
    for (let word of lines.join(" ").slice(prefix.length).split(/\s+/)) {
        if (word === "") {
            continue;
        }
        // a marker-like or key-like word starting a line would read as a list item or trailer on the next reflow,
        // so keep it with the word before
        if (words.length > 0 && (markerPattern.test(word) || keyPattern.test(word))) {
            words[words.length - 1] += " " + word;
        } else {
            words.push(word);
        }
    }

    let result: string[] = [];
    let current = prefix;
    let started = false;
    for (let word of words) {
        // a word longer than the width gets a line of its own rather than being split
        if (started && current.length + 1 + word.length > width) {
            result.push(current);
            current = hang + word;
        } else {
            current += (started ? " " : "") + word;
        }
        started = true;
    }
    result.push(current);

    return result;
}
