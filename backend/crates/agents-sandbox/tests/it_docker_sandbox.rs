//! Live Docker sandbox smoke tests (skipped cleanly when local sandbox images are absent).

use agents_sandbox::{CodeLanguage, DockerSandboxExecutor};

#[tokio::test]
async fn docker_sandbox_builds_react_mermaid_and_runs_python_with_png_output() {
    let exec = DockerSandboxExecutor::default();
    let status = exec.probe_status().await;
    if !status.docker_available || !status.web_image_ready || !status.python_image_ready {
        // Skip cleanly on hosts without local sandbox images built.
        return;
    }
    let react = exec
        .build_react_preview(
            r#"import { useState } from "react";
import { Calculator } from "lucide-react";
export default function App() {
  const [n, setN] = useState(0);
  return <div className="p-6 bg-slate-900 text-white"><button onClick={() => setN(n+1)}><Calculator size={16}/> {n}</button></div>;
}"#,
            "Calculator",
        )
        .await;
    assert!(react.is_ok(), "react build failed: {:?}", react.err());
    if let Ok(built) = react {
        assert!(built.html.contains("bg-slate-900"));
        assert!(built.html.contains("rantai-prism"));
    }

    let mermaid = exec
        .build_mermaid_preview("graph TD; A[User]-->B[RantAI];", "Arch")
        .await;
    assert!(mermaid.is_ok(), "mermaid build failed: {:?}", mermaid.err());

    let py = exec
        .run_code(
            CodeLanguage::Python,
            "import matplotlib.pyplot as plt\nprint('HELLO_SANDBOX')\nplt.plot([1,2,3],[1,4,9])\nplt.savefig('chart.png')\n",
        )
        .await;
    assert!(py.is_ok(), "python run failed: {:?}", py.err());
    if let Ok(res) = py {
        assert_eq!(res.exit_code, 0);
        assert!(res.stdout.contains("HELLO_SANDBOX"));
        assert_eq!(res.outputs.len(), 1);
        assert_eq!(
            res.outputs.first().map(|f| f.filename.as_str()),
            Some("chart.png")
        );
        assert_eq!(
            res.outputs.first().map(|f| f.mime_type.as_str()),
            Some("image/png")
        );
    }
}
