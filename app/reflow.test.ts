import { describe, it, expect } from "vitest";
import { reflow } from "./reflow";

describe("reflow", () => {
    it("joins short lines and wraps at the width", () => {
        let text = "one two\nthree four five\nsix";
        expect(reflow(text, 14)).toBe("one two three\nfour five six");
    });

    it("never produces a line longer than the width when words fit", () => {
        let text = "The revision description textarea is resizable, but its height reset on every selection change.";
        for (let line of reflow(text, 20).split("\n")) {
            expect(line.length).toBeLessThanOrEqual(20);
        }
    });

    it("keeps blank lines as paragraph breaks", () => {
        let text = "aaa bbb\nccc\n\nddd\neee";
        expect(reflow(text, 80)).toBe("aaa bbb ccc\n\nddd eee");
    });

    it("hangs list item continuations under the text", () => {
        let text = "- one two three four";
        expect(reflow(text, 10)).toBe("- one two\n  three\n  four");
    });

    it("starts a new paragraph at each list item", () => {
        let text = "- one\n- two\nthree";
        expect(reflow(text, 80)).toBe("- one\n- two three");
    });

    it("handles numbered items", () => {
        let text = "1. alpha beta gamma";
        expect(reflow(text, 12)).toBe("1. alpha\n   beta\n   gamma");
    });

    it("keeps the leading indent", () => {
        let text = "    indented text that wraps";
        expect(reflow(text, 16)).toBe("    indented\n    text that\n    wraps");
    });

    it("puts a word longer than the width on its own line", () => {
        let text = "see https://example.com/a/very/long/path for details";
        expect(reflow(text, 20)).toBe("see\nhttps://example.com/a/very/long/path\nfor details");
    });

    it("never starts a line with a dash or number that would read as a list item", () => {
        let once = reflow("aaaa bbbb - cccc dddd step 2. then", 9);
        expect(once).toBe("aaaa\nbbbb -\ncccc dddd\nstep 2.\nthen");
        expect(reflow(once, 9)).toBe(once);
    });

    it("leaves a trailer block untouched", () => {
        let text = "body text\n\nSigned-off-by: A <a@example.com>\nCo-authored-by: B <b@example.com>";
        expect(reflow(text, 30)).toBe(text);
    });

    it("leaves a single long hyphenated trailer untouched", () => {
        let text = "body text\n\nCo-authored-by: Some Name <12345678+someone@users.noreply.github.com>";
        expect(reflow(text, 30)).toBe(text);
    });

    it("keeps a hyphenated trailer on its own line next to other lines", () => {
        let text = "Signed-off-by: A <a@example.com>\n(cherry picked from commit abc123)";
        expect(reflow(text, 72)).toBe(text);
    });

    it("keeps a trailer block that mixes plain and hyphenated keys", () => {
        let text = "Fixes: some long issue description here\nSigned-off-by: Alice <alice@example.com>";
        expect(reflow(text, 30)).toBe(text);
    });

    it("keeps plain trailers on their own lines next to other lines", () => {
        let text = "Fixes: #1\nCloses: #2\n(cherry picked from commit abc)";
        expect(reflow(text, 72)).toBe(text);
    });

    it("never starts a line with a word that would read as a trailer key", () => {
        let once = reflow("mention the long-standing re-run: it fails often here", 26);
        expect(once).toBe("mention the\nlong-standing re-run: it\nfails often here");
        expect(reflow(once, 80)).toBe("mention the long-standing re-run: it fails often here");
    });

    it("wraps a single long line that starts like a trailer", () => {
        expect(reflow("Note: this line is longer than the width", 20)).toBe(
            "Note: this line is\nlonger than the\nwidth",
        );
    });

    it("leaves a single short line unchanged", () => {
        expect(reflow("fix: typo", 72)).toBe("fix: typo");
    });
});
