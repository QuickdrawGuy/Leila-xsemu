import { useEffect, useRef, useState } from "react";
import { api, ShopItem } from "../lib/api";
import banner from "../assets/workshop-banner.png";

const MOST = 80;
const AHEAD = 300;
const seen = new Map<string, Promise<string>>();

function fetchPicture(item: ShopItem, index: number) {
  const key = `${item.id} ${item.version} ${index}`;
  const had = seen.get(key);
  if (had) {
    seen.delete(key);
    seen.set(key, had);
    return had;
  }
  const got = api.workshopPicture(item.id, index);
  got.catch(() => { if (seen.get(key) === got) seen.delete(key); });
  seen.set(key, got);
  if (seen.size > MOST) seen.delete(seen.keys().next().value!);
  return got;
}

export function Picture({ item, index = 0, eager = false }: { item: ShopItem; index?: number; eager?: boolean }) {
  const box = useRef<HTMLSpanElement>(null);
  const [near, setNear] = useState(eager);
  const [src, setSrc] = useState("");
  const { id, version, pictures } = item;
  const wanted = index < pictures;

  useEffect(() => {
    if (near || !wanted || !box.current) return;
    const watch = new IntersectionObserver((all) => { if (all.some((e) => e.isIntersecting)) setNear(true); }, { rootMargin: `${AHEAD}px` });
    watch.observe(box.current);
    return () => watch.disconnect();
  }, [near, wanted]);
  useEffect(() => {
    setSrc("");
    if (!near || !wanted) return;
    let here = true;
    fetchPicture(item, index).then((data) => { if (here && data.startsWith("data:image/")) setSrc(data); }, () => {});
    return () => { here = false; };
  }, [near, wanted, id, version, index]);

  return (
    <span ref={box} className="shop-picture">
      {src
        ? <img src={src} alt="" draggable={false} onError={() => setSrc("")} />
        : <img className="shop-banner" src={banner} alt="" draggable={false} />}
    </span>
  );
}
