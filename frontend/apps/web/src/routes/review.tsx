import { useLocation } from "@tanstack/react-router";
import { InviteMotionReview } from "../features/prisms/motion/invite/InviteMotionReview";
import { readInviteToken } from "../features/prisms/motion/invite/inviteReview";
import { api } from "../lib/api";

/** `/review#<token>`: the token stays in the fragment, so it never reaches a request log. */
export function ReviewRoute() {
  const hash = useLocation({ select: (l) => l.hash });
  const token = readInviteToken(hash);
  return <InviteMotionReview key={token ?? "none"} api={api} token={token} />;
}
