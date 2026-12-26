import { Link } from "react-router-dom";
import { OpenPage } from "../components/OpenPage";

export function NotFound() {
  return (
    <OpenPage title="Page not found">
      <p className="text-sm">There is no page at this address. Check it for a typing error, or start from your migrations.</p>
      <p className="text-sm"><Link to="/" className="text-accent-hover underline">Go to your migrations</Link></p>
    </OpenPage>
  );
}
