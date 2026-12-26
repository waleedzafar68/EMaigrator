import { useState } from "react";
import type { Link } from "../api/events";
import { LOST } from "./states/ReconnectingIndicator";

/** The one voice of a page that changes by itself. It speaks when `text` changes, and when the connection is lost or back. */
export function Announcer({ text, link }: { text: string; link: Link }) {
  const [last, setLast] = useState({ text, link, words: text });
  if (last.text !== text || last.link !== link) {
    const words = last.link === link ? text : link === "reconnecting" ? LOST : last.link === "reconnecting" ? `The connection is back. ${text}` : text;
    setLast({ text, link, words });
  }
  return <p role="status" className="sr-only">{last.words}</p>;
}
