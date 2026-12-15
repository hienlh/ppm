import { createRoot } from "react-dom/client";
import { ApprovalCard } from "../../../../src/web/components/chat/approval-card";
import "./style.css";
document.documentElement.classList.add("dark");
const approval = await fetch("/card.json").then(r=>r.json());
createRoot(document.getElementById("root")!).render(<main style={{maxWidth:650,margin:"32px auto",padding:16}}>
  <ApprovalCard approval={approval} onRespond={(requestId,approved)=>void fetch("/answer",{method:"POST",body:JSON.stringify({requestId,approved})})}/>
</main>);
