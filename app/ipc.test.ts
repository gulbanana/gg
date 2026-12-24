import { describe, it, expect, beforeEach, afterEach } from "vitest";
import { get } from "svelte/store";
import { setupMocks, cleanupMocks } from "./mocks";
import { mutate } from "./ipc";
import { currentInput, currentMutation } from "./stores";
import type { MutationResult } from "./messages/MutationResult";

type Answers = Record<string, string>;

describe("mutate", () => {
    let unsubscribe = () => {};
    let received: Answers[];

    // like the backend, starts over on each call and stops at the first thing it doesn't know
    beforeEach(() => {
        received = [];
        setupMocks((cmd, args: any) => {
            if (cmd !== "git_fetch") return undefined;
            let answers: Answers = args.mutation.input?.fields ?? {};
            received.push(answers);

            let request = (label: string): MutationResult => ({
                type: "InputRequired",
                request: { title: "", detail: "", fields: [{ key: label, label, choices: [] }] },
            });
            if (received.length > 5) return { type: "PreconditionError", message: "not converging" };
            if (!("Username" in answers)) return request("Username");
            if (answers["Password"] !== "right") return request("Password");
            return { type: "Unchanged" };
        });
    });

    afterEach(async () => {
        unsubscribe();
        currentMutation.set(null);
        await cleanupMocks();
    });

    function respond(...responses: (string | null)[]) {
        unsubscribe = currentInput.subscribe((input) => {
            if (!input) return;
            let value = responses.shift() ?? null;
            let label = input.fields[0].label;
            queueMicrotask(() => input.callback(value === null ? null : { fields: { [label]: value } }));
        });
    }

    it("keeps earlier answers when a retry needs more input", async () => {
        respond("me", "right");

        expect(await mutate("git_fetch", {})).toBe(true);
        expect(received).toEqual([{}, { Username: "me" }, { Username: "me", Password: "right" }]);
    });

    it("replaces an answer when asked again", async () => {
        respond("me", "wrong", "right");

        expect(await mutate("git_fetch", {})).toBe(true);
        expect(received.at(-1)).toEqual({ Username: "me", Password: "right" });
    });

    it("stops when cancelled, and forgets the answers", async () => {
        respond("me", null, null);

        expect(await mutate("git_fetch", {})).toBe(false);
        expect(received.length).toBe(2);
        expect(get(currentMutation)).toMatchObject({ value: { message: "Authentication cancelled" } });

        expect(await mutate("git_fetch", {})).toBe(false);
        expect(received.at(-1)).toEqual({});
    });
});
