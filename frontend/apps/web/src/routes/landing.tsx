import { useNavigate } from "@tanstack/react-router";
import { LandingPage } from "../features/landing/LandingPage";

export function LandingRoute() {
  const navigate = useNavigate();
  return <LandingPage onNavigate={(to) => void navigate({ to })} />;
}
