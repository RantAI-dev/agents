import { ThemeProvider } from "@rantai/ui";
import { Outlet } from "@tanstack/react-router";

export function RootLayout() {
  return (
    <ThemeProvider>
      <Outlet />
    </ThemeProvider>
  );
}
