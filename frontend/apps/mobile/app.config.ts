// Expo reads this at `expo start` / EAS build time. All values come from `buildAppConfig`, which
// only reads public `EXPO_PUBLIC_*` variables, so no secret can be baked into the binary.
import { buildAppConfig } from "./src/config/appConfig";

export default () => buildAppConfig(process.env);
