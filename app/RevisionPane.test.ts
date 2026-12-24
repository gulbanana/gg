import { describe, it, expect, beforeEach, afterEach } from "vitest";
import { render, fireEvent } from "@testing-library/svelte";
import type { RevsResult } from "./messages/RevsResult";
import type { RepoConfig } from "./messages/RepoConfig";
import { setupMocks, cleanupMocks } from "./mocks";

function createMockRevs(
    commitHex = "deadbeef1234",
    changeHex = "abc123def456",
    description = "Test commit message",
): Extract<RevsResult, { type: "Detail" }> {
    let mockId = {
        change: {
            type: "ChangeId" as const,
            hex: changeHex,
            prefix: changeHex.slice(0, 3),
            rest: changeHex.slice(3),
            offset: null,
            is_divergent: false,
        },
        commit: {
            type: "CommitId" as const,
            hex: commitHex,
            prefix: commitHex.slice(0, 4),
            rest: commitHex.slice(4),
        },
    };

    return {
        type: "Detail",
        set: {
            from: mockId,
            to: mockId,
        },
        headers: [
            {
                id: mockId,
                description: { lines: description.split("\n") },
                author: {
                    email: "test@example.com",
                    name: "Test User",
                    timestamp: "2024-01-15T12:00:00Z",
                },
                has_conflict: false,
                is_working_copy: false,
                working_copy_of: null,
                is_immutable: false,
                refs: [],
                parent_ids: [],
            },
        ],
        parents: [],
        changes: [],
        conflicts: [],
    };
}

describe("RevisionPane", () => {
    beforeEach(() => {
        setupMocks();
    });

    afterEach(async () => {
        await cleanupMocks();
    });

    it("renders revision details with mocked data", async () => {
        const { default: RevisionPane } = await import("./RevisionPane.svelte");

        let mockRevs = createMockRevs();
        const { container } = render(RevisionPane, {
            props: {
                revs: mockRevs,
            },
        });

        // should display the change id
        expect(container.textContent).toContain("abc123de");

        // should display the commit id
        expect(container.textContent).toContain("deadbeef");

        // should display the description in the textarea
        let textarea = container.querySelector("textarea");
        expect(textarea).not.toBeNull();
        expect(textarea?.value).toBe("Test commit message");

        // should display the author
        expect(container.textContent).toContain("Test User");
    });

    it("preserves an undescribed message when the commit id changes", async () => {
        const { default: RevisionPane } = await import("./RevisionPane.svelte");

        let { container, rerender } = render(RevisionPane, {
            props: { revs: createMockRevs() },
        });

        let textarea = container.querySelector("textarea")!;
        textarea.value = "desc";
        await fireEvent.input(textarea);

        await rerender({ revs: createMockRevs("feed5678abcd") });

        expect(container.querySelector("textarea")?.value).toBe("desc");
    });

    it("preserves an undescribed message when the pane is remounted", async () => {
        const { default: RevisionPane } = await import("./RevisionPane.svelte");

        let first = render(RevisionPane, { props: { revs: createMockRevs() } });
        let textarea = first.container.querySelector("textarea")!;
        textarea.value = "desc";
        await fireEvent.input(textarea);
        first.unmount();

        let second = render(RevisionPane, { props: { revs: createMockRevs("feed5678abcd") } });

        expect(second.container.querySelector("textarea")?.value).toBe("desc");
    });

    it("discards an undescribed message when the change id changes", async () => {
        const { default: RevisionPane } = await import("./RevisionPane.svelte");

        let first = render(RevisionPane, { props: { revs: createMockRevs() } });
        let textarea = first.container.querySelector("textarea")!;
        textarea.value = "desc";
        await fireEvent.input(textarea);
        first.unmount();

        let second = render(RevisionPane, {
            props: { revs: createMockRevs("feed5678abcd", "999888777666", "Other message") },
        });

        expect(second.container.querySelector("textarea")?.value).toBe("Other message");
    });

    it("is clean after saving, regardless of surrounding newlines", async () => {
        const { default: RevisionPane } = await import("./RevisionPane.svelte");

        for (let typed of ["desc", "desc\n", "desc\n\n", "\ndesc"]) {
            let { container, rerender, unmount } = render(RevisionPane, {
                props: { revs: createMockRevs("deadbeef1234", "abc123def456", "") },
            });
            let describeButton = () =>
                [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("Describe"))!;

            let textarea = container.querySelector("textarea")!;
            textarea.value = typed;
            await fireEvent.input(textarea);
            expect(describeButton().disabled).toBe(false);

            await rerender({ revs: createMockRevs("feed5678abcd", "abc123def456", "desc\n") });
            expect(describeButton().disabled).toBe(true);

            // no longer a draft, so external changes show up
            await rerender({ revs: createMockRevs("cafe5678abcd", "abc123def456", "external\n") });
            expect(textarea.value).toBe("external");
            unmount();
        }
    });

    it("keeps a trailing newline while typing", async () => {
        const { default: RevisionPane } = await import("./RevisionPane.svelte");

        let { container, rerender } = render(RevisionPane, {
            props: { revs: createMockRevs("deadbeef1234", "abc123def456", "desc\n") },
        });
        let textarea = container.querySelector("textarea")!;
        expect(textarea.value).toBe("desc");

        textarea.value = "desc\n";
        await fireEvent.input(textarea);
        expect(textarea.value).toBe("desc\n");

        await rerender({ revs: createMockRevs("feed5678abcd", "abc123def456", "desc\n") });
        expect(textarea.value).toBe("desc\n");
    });

    it("reflows the selected lines on Alt+Q", async () => {
        let { default: RevisionPane } = await import("./RevisionPane.svelte");
        let { repoConfigEvent } = await import("./stores");
        repoConfigEvent.set({ type: "Workspace", description_wrap: 12 } as RepoConfig);

        let { container } = render(RevisionPane, {
            props: { revs: createMockRevs("deadbeef1234", "abc123def456", "subject\n\none two three four") },
        });
        let textarea = container.querySelector("textarea")!;
        textarea.focus();
        textarea.setSelectionRange(9, 12);
        await fireEvent.keyDown(textarea, { key: "œ", code: "KeyQ", altKey: true });

        expect(textarea.value).toBe("subject\n\none two\nthree four");
        repoConfigEvent.set({ type: "Initial" });
    });

    it("does not reflow a line whose newline is the only part selected", async () => {
        let { default: RevisionPane } = await import("./RevisionPane.svelte");
        let { repoConfigEvent } = await import("./stores");
        repoConfigEvent.set({ type: "Workspace", description_wrap: 72 } as RepoConfig);

        let { container } = render(RevisionPane, {
            props: { revs: createMockRevs("deadbeef1234", "fff000111222", "subject\nbody one\nbody two") },
        });
        let textarea = container.querySelector("textarea")!;
        textarea.focus();
        textarea.setSelectionRange(7, 24);
        await fireEvent.keyDown(textarea, { key: "œ", code: "KeyQ", altKey: true });

        expect(textarea.value).toBe("subject\nbody one body two");
        repoConfigEvent.set({ type: "Initial" });
    });

    it("leaves Alt+Q to type normally when nothing is selected", async () => {
        let { default: RevisionPane } = await import("./RevisionPane.svelte");

        let { container } = render(RevisionPane, { props: { revs: createMockRevs() } });
        let textarea = container.querySelector("textarea")!;
        textarea.focus();
        textarea.setSelectionRange(4, 4);

        expect(await fireEvent.keyDown(textarea, { key: "œ", code: "KeyQ", altKey: true })).toBe(true);
    });
});
