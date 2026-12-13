const plans = [
  { name: 'Free', price: '$0', features: ['100 notes', 'Basic search', '1 device'] },
  { name: 'Plus', price: '$6', features: ['Unlimited notes', 'Full-text search', 'All devices'], featured: true },
  { name: 'Team', price: '$12', features: ['Shared spaces', 'Admin controls', 'Priority support'] },
];
document.getElementById('plans').innerHTML = plans
  .map((plan) => `<article class="plan${plan.featured ? ' featured' : ''}">
      <h3>${plan.name}</h3><div class="price">${plan.price}<small>/month</small></div>
      <ul>${plan.features.map((feature) => `<li>${feature}</li>`).join('')}</ul></article>`)
  .join('');
fetch('/api/announcement.json')
  .then((response) => response.json())
  .then((data) => console.log('announcement', data))
  .catch((error) => console.error('Announcement failed to load:', error.message));
