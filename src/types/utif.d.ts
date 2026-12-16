/** The part of UTIF.js (photopea/UTIF.js, MIT) the TIFF converter uses; the package ships no types. */
declare module "utif" {
  interface TiffPage {
    width: number;
    height: number;
    /** Tag 256 (ImageWidth) and 257 (ImageLength), as UTIF reads them before the page is decoded. */
    t256?: number[];
    t257?: number[];
    subIFD?: TiffPage[];
    [tag: string]: unknown;
  }
  interface Utif {
    decode(buffer: ArrayBuffer): TiffPage[];
    decodeImage(buffer: ArrayBuffer, page: TiffPage, pages?: TiffPage[]): void;
    toRGBA8(page: TiffPage): Uint8Array;
    encodeImage(rgba: ArrayBuffer | Uint8Array, width: number, height: number, metadata?: unknown): ArrayBuffer;
  }
  const UTIF: Utif;
  export default UTIF;
}
