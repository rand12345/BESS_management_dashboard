import { Drawer, type DrawerProps } from "@mantine/core";
import { useMediaQuery } from "@mantine/hooks";

export function Sheet(props: Omit<DrawerProps, "position">) {
  const mobile = useMediaQuery("(max-width: 767px)");
  return <Drawer {...props} position={mobile ? "bottom" : "right"}
    size={mobile ? "85dvh" : "md"} className="detail-sheet"
    styles={{ body: { overflow: "hidden", minHeight: 0 },
      content: { overflow: "hidden", display: "flex", flexDirection: "column" }, header: { flexShrink: 0 } }} />;
}
