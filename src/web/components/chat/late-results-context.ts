import { createContext } from "react";
import type { ChatEvent } from "../../../types/chat";

/** Results that sit in a later message than their call, for the rows of one transcript. */
export const LateResultsContext = createContext<ReadonlyMap<string, ChatEvent>>(new Map());

/** The rows come from a page that cannot say how their turn ended: a call with no result is No result. */
export const OutcomeUnknownContext = createContext(false);
