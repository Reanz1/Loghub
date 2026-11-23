<script lang="ts">
  /*
   * The picture on a guest's postage stamp (lib/stamp.ts): flat shapes in a
   * few inks, like a printed travel stamp. A sky with the sun (or the moon
   * and a few stars), rolling hills, and the guest's kind as the subject.
   * Drawn on 160 x 56 units and framed tighter (8..152 x 8..56); the stamp
   * crops it from the middle and keeps the ground.
   */
  import type { StampLook } from '../lib/stamp';

  let { look }: { look: StampLook } = $props();
  const p = $derived(look.palette);
  const cloudX = $derived(look.lightX > 72 ? 26 : 104);
</script>

<svg class="stamp-art" viewBox="8 8 144 48" preserveAspectRatio="xMidYMax slice" aria-hidden="true" focusable="false">
  <rect width="160" height="56" fill={p.sky} />
  {#if p.night}
    <g fill={p.light} opacity="0.75">
      <circle cx="30" cy="22" r="0.9" /><circle cx="52" cy="14" r="0.7" /><circle cx="118" cy="25" r="0.9" />
      <circle cx="134" cy="16" r="0.7" /><circle cx="98" cy="13" r="0.8" /><circle cx="70" cy="27" r="0.6" />
    </g>
    <circle cx={look.lightX} cy="19" r="7" fill={p.light} />
    <circle cx={look.lightX + 3.6} cy="16.6" r="6.2" fill={p.sky} />
  {:else}
    <circle cx={look.lightX} cy="20" r="7.5" fill={p.light} />
    <g fill="#fbf6e8" opacity="0.92">
      <rect x={cloudX} y="22" width="24" height="5" rx="2.5" />
      <rect x={cloudX + 6} y="18.5" width="11" height="6" rx="3" />
      <rect x={cloudX + 34} y="15" width="14" height="3.6" rx="1.8" />
    </g>
  {/if}
  <path
    d="M0 37 C18 29 34 29 52 34 S88 41 104 33 S140 27 160 32 V56 H0Z"
    fill={p.hillBack}
    transform={look.flip === -1 ? 'matrix(-1 0 0 1 160 0)' : undefined}
  />

  {#if look.subject === 'containers'}
    <!-- a little dock: water, a timber pier, three containers -->
    <rect y="47" width="160" height="9" fill={p.night ? '#3a5f7c' : '#5b86a6'} />
    <path d="M8 51.5 q3 -1.4 6 0 t6 0 M118 53 q3 -1.4 6 0 t6 0 M136 50 q3 -1.4 6 0" fill="none" stroke="#dbe7ef" stroke-width="0.8" opacity="0.7" />
    <rect x="36" y="47" width="3" height="7" fill="#6e4b29" />
    <rect x="120" y="47" width="3" height="7" fill="#6e4b29" />
    <rect x="30" y="43" width="98" height="4" fill="#8d6439" />
    <rect x="30" y="43" width="98" height="1" fill="#b48a5a" />
    <rect x="44" y="31" width="30" height="12" fill="#d2503f" />
    <rect x="75" y="31" width="30" height="12" fill="#3f7fb0" />
    <rect x="58" y="19" width="30" height="12" fill="#e8b93a" />
    <g stroke="rgba(30, 15, 5, 0.22)" stroke-dasharray="1 2.2">
      <line x1="46" x2="72" y1="37" y2="37" stroke-width="8" />
      <line x1="77" x2="103" y1="37" y2="37" stroke-width="8" />
      <line x1="60" x2="86" y1="25" y2="25" stroke-width="8" />
    </g>
    <g fill="rgba(255, 255, 255, 0.28)">
      <rect x="44" y="31" width="30" height="1" /><rect x="75" y="31" width="30" height="1" /><rect x="58" y="19" width="30" height="1" />
    </g>
    <path d="M44 43 h61 M58 31 h30" stroke="rgba(30, 15, 5, 0.3)" stroke-width="0.8" />
  {:else}
    <path d="M0 47 C30 43 58 44 80 46 S130 49 160 45 V56 H0Z" fill={p.hillFront} />
    {#if look.subject === 'tower'}
      <!-- a computer tower on the grass, its screen beside it -->
      <ellipse cx="78" cy="48.4" rx="17" ry="1.8" fill="rgba(20, 10, 0, 0.2)" />
      <polygon points="86,20 91,17 91,46 86,48" fill="#a8a090" />
      <polygon points="70,20 75,17 91,17 86,20" fill="#f8f4ea" />
      <rect x="70" y="20" width="16" height="28" fill="#e6e0d1" />
      <rect x="72" y="23" width="12" height="2.6" fill="#554e47" />
      <rect x="72" y="27.2" width="12" height="2.6" fill="#554e47" />
      <g fill="#b5ad9c"><rect x="72" y="33" width="12" height="0.8" /><rect x="72" y="35" width="12" height="0.8" /><rect x="72" y="37" width="12" height="0.8" /></g>
      <circle cx="73.8" cy="43" r="1.1" fill="#4f8f55" />
      <circle cx="77.2" cy="43" r="1.1" fill="#e8b93a" />
      <circle cx="82" cy="43" r="1.6" fill="none" stroke="#554e47" stroke-width="0.8" />
      <rect x="54.5" y="41" width="3" height="4.5" fill="#6d665c" />
      <rect x="51" y="45" width="10" height="1.6" rx="0.8" fill="#6d665c" />
      <rect x="47" y="28.5" width="18" height="13" rx="1.2" fill="#3b352f" />
      <rect x="48.4" y="29.9" width="15.2" height="10.2" fill="#2d4a62" />
      <g fill="#a9d2f0"><rect x="50" y="32" width="6" height="1.2" /><rect x="50" y="34.6" width="9.5" height="1.2" /><rect x="50" y="37.2" width="4" height="1.2" fill="#7aa872" /></g>
    {:else}
      <!-- a cabin and a pine -->
      <rect x="104" y="38" width="2.6" height="9" fill="#6e4b29" />
      <polygon points="105.3,17 97,31 113.6,31" fill={p.night ? '#36604a' : '#4f8f55'} />
      <polygon points="105.3,23 95,40 115.6,40" fill={p.night ? '#36604a' : '#4f8f55'} />
      <rect x="84" y="21" width="4" height="9" fill="#8d6439" />
      <rect x="58" y="32" width="34" height="15" fill="#c09668" />
      <path d="M58 35.5 h34 M58 39 h34 M58 42.5 h34" stroke="rgba(60, 35, 10, 0.28)" stroke-width="0.7" />
      <polygon points="54,33 75,19 96,33" fill="#a3231b" />
      <path d="M54 33 L75 19 L96 33" fill="none" stroke="#7d1d14" stroke-width="1" />
      <rect x="71" y="38" width="7" height="9" fill="#6e4b29" />
      <g fill={p.night ? '#e8b93a' : '#f2e7c4'} stroke="#6e4b29" stroke-width="0.8">
        <rect x="61.5" y="36" width="7" height="6" /><rect x="81.5" y="36" width="7" height="6" />
      </g>
      <path d="M65 36 v6 M61.5 39 h7 M85 36 v6 M81.5 39 h7" stroke="#6e4b29" stroke-width="0.6" />
    {/if}
  {/if}
</svg>
